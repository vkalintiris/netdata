// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::configuration::Author;
use crate::definition::Definition;

const CLOCK: i64 = 1_700_000_000;

fn event(alert: u32, name: &str, old_status: Status, status: Status) -> Event {
    Event {
        number: 0,
        alert,
        event: 1,
        global_id: 0,
        transition: [alert as u8; 16],
        name: name.as_bytes().into(),
        chart: b"system.cpu"[..].into(),
        hash: [7; 16],
        when: CLOCK,
        old_status,
        status,
        old_value: 1.0,
        value: 2.0,
        duration: 0,
        raised_for: 0,
        delay: 0,
        due: CLOCK,
        last_repeat: 0,
        replaces: 0,
    }
}

fn who(name: &str) -> Who<'_> {
    Who {
        name: name.as_bytes(),
        chart: b"system.cpu",
        hash: [7; 16],
    }
}

fn loaded(number: u32, alert: u32, status: Status, flags: u32) -> Entry {
    let event = Event {
        number,
        ..event(alert, "a", Status::Clear, status)
    };
    Entry::new(event, with(flags | flags::SAVED))
}

fn with(flags: u32) -> State {
    State {
        flags,
        ..State::default()
    }
}

fn add(log: &mut Log, alert: u32, old_status: Status, status: Status) -> Added {
    let event = event(alert, &format!("alert{alert}"), old_status, status);
    log.add(event, State::default())
}

fn numbers(log: &Log) -> Vec<u32> {
    log.entries().map(|entry| entry.event.number).collect()
}

#[test]
fn an_event_replaces_the_last_one_of_its_alert() {
    let mut log = Log::default();
    let first = add(&mut log, 1, Status::Removed, Status::Clear);
    let other = add(&mut log, 2, Status::Removed, Status::Clear);
    let second = add(&mut log, 1, Status::Clear, Status::Warning);
    let third = add(&mut log, 1, Status::Warning, Status::Clear);

    assert!(first.before.is_none() && other.before.is_none());
    assert!(Arc::ptr_eq(second.before.as_ref().unwrap(), &first.entry));
    assert!(Arc::ptr_eq(third.before.as_ref().unwrap(), &second.entry));
    assert_eq!(second.entry.event.replaces, first.entry.event.number);
    let of = |added: &Added| (added.entry.flags(), added.entry.now().updated_by);
    assert_eq!(of(&first), (flags::UPDATED, second.entry.event.number));
    assert_eq!(of(&second), (flags::UPDATED, third.entry.event.number));
    assert_eq!((of(&third), of(&other)), ((0, 0), (0, 0)));
}

#[test]
fn an_entry_that_is_superseded_is_not_replaced() {
    let mut log = Log::default();
    let first = add(&mut log, 1, Status::Removed, Status::Clear);
    let gone = add(&mut log, 2, Status::Clear, Status::Removed);
    log.supersede();
    assert_eq!(first.entry.flags(), flags::UPDATED);
    assert_eq!(gone.entry.flags(), 0);

    let next = add(&mut log, 1, Status::Removed, Status::Uninitialized);
    assert!(next.before.is_none() && next.entry.event.replaces == 0);
    assert_eq!(first.entry.now().updated_by, 0);
    assert!(
        add(&mut log, 2, Status::Removed, Status::Uninitialized)
            .before
            .is_some()
    );
}

#[test]
fn time_that_an_alert_is_raised_adds_up() {
    let mut log = Log::default();
    let mut raised_for = |old_status, status, duration| {
        let event = Event {
            duration,
            ..event(1, "a", old_status, status)
        };
        log.add(event, State::default()).entry.event.raised_for
    };
    assert_eq!(raised_for(Status::Clear, Status::Warning, 50), 0);
    assert_eq!(raised_for(Status::Warning, Status::Critical, 10), 10);
    assert_eq!(raised_for(Status::Critical, Status::Warning, 20), 30);
    assert_eq!(raised_for(Status::Warning, Status::Clear, 5), 35);
    // as in C, the event before was no change between two raised states
    assert_eq!(raised_for(Status::Clear, Status::Warning, 7), 0);
    assert_eq!(raised_for(Status::Warning, Status::Clear, 9), 9);
}

#[test]
fn a_repetition_is_no_line_but_has_a_number() {
    let mut log = Log::default();
    let first = add(&mut log, 1, Status::Clear, Status::Warning);
    let again = Event {
        duration: 5,
        ..event(1, "alert1", Status::Critical, Status::Warning)
    };
    let again = log.repeat(again, State::default());
    assert_eq!(again.event.number, first.entry.event.number + 1);
    assert_eq!((again.event.raised_for, again.event.replaces), (5, 0));
    assert_eq!(first.entry.flags(), 0);
    let next = add(&mut log, 1, Status::Warning, Status::Clear);
    assert_eq!(next.entry.event.number, first.entry.event.number + 2);
    assert_eq!(next.entry.event.replaces, first.entry.event.number);
    assert_eq!(numbers(&log).len(), 2);
}

#[test]
fn numbers_go_on() {
    let clock = CLOCK as u32;
    let mut log = Log::default();
    assert_eq!(log.last_number(), 0);
    // without anything known they begin at the clock
    log.load(Vec::new(), Last::default(), CLOCK);
    assert_eq!(log.last_number(), clock);
    let first = add(&mut log, 1, Status::Removed, Status::Clear);
    assert_eq!(first.entry.event.number, clock + 1);
    assert_eq!(log.numbers_of_new().alert, clock + 1);
    log.take_number();
    assert_eq!(log.numbers_of_new().alert, clock + 2);

    // a load goes back to none of them
    log.clear();
    log.load(
        vec![loaded(5, 5, Status::Removed, 0)],
        Last { alert: 5, entry: 5 },
        CLOCK,
    );
    assert_eq!(log.last_number(), clock + 1);
    assert_eq!(log.numbers_of_new().alert, clock + 2);

    let mut log = Log::default();
    // the database has more than the entries whose rule is known
    let last = Last {
        alert: 8,
        entry: 95,
    };
    log.load(vec![loaded(90, 5, Status::Removed, 0)], last, CLOCK);
    assert_eq!((log.last_number(), log.numbers_of_new().alert), (95, 9));
}

#[test]
fn an_alert_that_is_made_again_keeps_its_number() {
    let mut log = Log::default();
    assert_eq!(log.find(&who("alert3")), None);
    for event_number in [8, 9] {
        let event = Event {
            event: event_number,
            ..event(3, "alert3", Status::Clear, Status::Removed)
        };
        log.add(event, State::default());
    }
    let known = Numbers {
        alert: 3,
        next_event: 10,
    };
    assert_eq!(log.find(&who("alert3")), Some(known));

    assert_eq!(log.find(&who("alert4")), None);
    let on_other_chart = Who {
        chart: b"system.ram",
        ..who("alert3")
    };
    assert_eq!(log.find(&on_other_chart), None);
    let of_other_rule = Who {
        hash: [8; 16],
        ..who("alert3")
    };
    assert_eq!(log.find(&of_other_rule), None);
}

#[test]
fn a_load_tells_what_is_not_decided() {
    let mut log = Log::default();
    let undecided = log.load(
        vec![
            loaded(9, 1, Status::Removed, 0),
            loaded(3, 2, Status::Removed, flags::PROCESSED),
            loaded(4, 3, Status::Removed, flags::UPDATED),
            loaded(5, 4, Status::Warning, 0),
            loaded(2, 5, Status::Removed, flags::SILENCED),
        ],
        Last::default(),
        CLOCK,
    );
    let undecided: Vec<u32> = undecided.iter().map(|entry| entry.event.number).collect();
    assert_eq!(undecided, [9, 2]);
    // the order of the rows stays
    assert_eq!(numbers(&log), [9, 3, 4, 5, 2]);
    let found = log.with_numbers(&[2, 9, 77]);
    assert_eq!(found.len(), 2);
}

#[test]
fn what_is_finished_goes() {
    let day = 86_400;
    let old = |number, status, flags| {
        let entry = loaded(number, number, status, flags);
        let event = Event {
            when: CLOCK - day - 1,
            ..entry.event.clone()
        };
        Entry::new(event, with(flags | flags::SAVED))
    };
    let replaced = flags::UPDATED;
    let mut log = Log::default();
    log.load(
        vec![
            loaded(1, 1, Status::Warning, replaced),
            loaded(2, 2, Status::Warning, 0),
            loaded(3, 3, Status::Warning, replaced | flags::IS_REPEATING),
            loaded(4, 4, Status::Warning, replaced | flags::EXEC_IN_PROGRESS),
            loaded(5, 5, Status::Removed, 0),
            old(6, Status::Removed, 0),
            old(7, Status::Warning, 0),
        ],
        Last::default(),
        CLOCK,
    );
    // it is not in the database
    let unsaved = add(&mut log, 8, Status::Clear, Status::Warning);
    unsaved.entry.set(replaced);
    let last = unsaved.entry.event.number;

    log.forget_finished(CLOCK);
    assert_eq!(numbers(&log), [2, 3, 4, 5, 7, last]);
    unsaved.entry.set(flags::SAVED);
    log.forget_finished(CLOCK);
    assert_eq!(numbers(&log), [2, 3, 4, 5, 7]);

    // a second later the other day is over
    log.forget_finished(CLOCK + day);
    assert_eq!(numbers(&log), [2, 3, 4, 5, 7]);
    log.forget_finished(CLOCK + day + 1);
    assert_eq!(numbers(&log), [2, 3, 4, 7]);
}

#[test]
fn old_entries_go() {
    let mut log = Log::default();
    log.load(
        vec![
            loaded(1, 1, Status::Warning, flags::UPDATED | flags::IS_REPEATING),
            loaded(2, 2, Status::Warning, 0),
            loaded(
                3,
                3,
                Status::Warning,
                flags::UPDATED | flags::EXEC_IN_PROGRESS,
            ),
        ],
        Last::default(),
        CLOCK,
    );
    log.forget_old(CLOCK + 3600, 3600);
    assert_eq!(numbers(&log), [1, 2, 3]);
    log.forget_old(CLOCK + 3601, 3600);
    assert_eq!(numbers(&log), [2, 3]);
}

#[test]
fn texts_go_when_the_entry_is_saved_and_decided() {
    let rule = Identified::new(Definition::default(), Author::User, Vec::new());
    let texts = Texts {
        rule: Arc::new(rule),
        chart_name: b"system.cpu"[..].into(),
        context: b"system.cpu"[..].into(),
        units: b"%"[..].into(),
        summary: Box::default(),
        info: Box::default(),
    };
    let texts = State {
        texts: Some(Arc::new(texts)),
        ..State::default()
    };
    for [first, second] in [
        [flags::SAVED, flags::PROCESSED],
        [flags::PROCESSED, flags::SAVED],
    ] {
        let event = event(1, "a", Status::Clear, Status::Warning);
        let entry = Entry::new(event, texts.clone());
        entry.set(first);
        assert!(entry.now().texts.is_some());
        entry.set(second);
        assert!(entry.now().texts.is_none());
    }
}

#[test]
fn what_was_sent_last_is_known_without_the_database() {
    let mut log = Log::default();
    let first = add(&mut log, 1, Status::Clear, Status::Warning).entry;
    let second = add(&mut log, 1, Status::Warning, Status::Critical).entry;
    let number = |entry: &Arc<Entry>| entry.event.number;
    assert_eq!(log.last_sent(1, number(&first)), None);
    log.note_sent(&second.event);
    // one that waited longer does not take the place of a newer one
    log.note_sent(&first.event);
    assert_eq!(log.last_sent(1, number(&first)), Some(Status::Critical));
    assert_eq!(log.last_sent(1, number(&second)), None);
    assert_eq!(log.last_sent(2, number(&first)), None);

    // it goes with the history, though the alert still has an entry
    log.forget_old(second.event.when + 3600, 3600);
    assert_eq!(log.last_sent(1, number(&first)), Some(Status::Critical));
    log.forget_old(second.event.when + 3601, 3600);
    assert_eq!(log.last_sent(1, number(&first)), None);
    assert_eq!(log.entries().count(), 2);

    log.note_sent(&second.event);
    log.clear();
    assert_eq!(log.last_sent(1, number(&first)), None);
}

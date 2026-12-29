// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use std::{
    sync::{
        Arc,
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(10);

/// Starts them one after the other while the turn is taken, and gives the order in which they went.
fn order(turns: &Arc<Turns>, of: &[(Haste, &'static str)]) -> Receiver<&'static str> {
    let (tell, order) = channel();
    for (number, &(haste, name)) in of.iter().enumerate() {
        let (mine, tell) = (turns.clone(), tell.clone());
        thread::spawn(move || {
            mine.take(haste);
            let _ = tell.send(name);
            mine.give_back();
        });
        let until = Instant::now() + PATIENCE;
        let waiting = || {
            let line = turn(&turns.line);
            line.urgent.len() + line.patient.len()
        };
        while waiting() <= number {
            assert!(Instant::now() < until, "{name} does not wait");
            thread::sleep(Duration::from_millis(1));
        }
    }
    order
}

fn all(order: &Receiver<&'static str>, count: usize) -> Vec<&'static str> {
    (0..count)
        .map(|_| order.recv_timeout(PATIENCE).expect("a turn"))
        .collect()
}

#[test]
fn urgent_ones_go_first_and_each_kind_in_its_order() {
    use Haste::{Patient, Urgent};
    let turns = Arc::new(Turns::default());
    turns.take(Urgent);
    let went = order(
        &turns,
        &[
            (Patient, "scan"),
            (Urgent, "alert"),
            (Patient, "clean-up"),
            (Urgent, "node"),
        ],
    );
    assert!(went.try_recv().is_err());
    turns.give_back();
    assert_eq!(all(&went, 4), ["alert", "node", "scan", "clean-up"]);
}

#[test]
fn a_patient_one_gets_its_turn_when_urgent_ones_come_without_a_pause() {
    let turns = Arc::new(Turns::default());
    turns.take(Haste::Urgent);
    let went = order(
        &turns,
        &[
            (Haste::Patient, "scan"),
            (Haste::Urgent, "alert"),
            (Haste::Urgent, "node"),
        ],
    );
    turn(&turns.line).went_before = MOST_BEFORE_A_PATIENT_ONE - 1;
    turns.give_back();
    assert_eq!(all(&went, 3), ["alert", "scan", "node"]);

    turns.take(Haste::Urgent);
    let went = order(
        &turns,
        &[(Haste::Patient, "scan"), (Haste::Urgent, "alert")],
    );
    turn(&turns.line).went_before = MOST_BEFORE_A_PATIENT_ONE;
    turns.give_back();
    assert_eq!(all(&went, 2), ["scan", "alert"]);
    assert_eq!(turn(&turns.line).went_before, 0);
}

#[test]
fn only_an_urgent_one_that_waits_wants_the_turn() {
    let turns = Arc::new(Turns::default());
    turns.take(Haste::Patient);
    assert!(!turns.is_wanted());
    let patient = order(&turns, &[(Haste::Patient, "clean-up")]);
    assert!(!turns.is_wanted());
    turns.give_back();
    assert_eq!(all(&patient, 1), ["clean-up"]);

    turns.take(Haste::Patient);
    let urgent = order(&turns, &[(Haste::Urgent, "alert")]);
    assert!(turns.is_wanted());
    turns.give_back();
    assert_eq!(all(&urgent, 1), ["alert"]);
    turns.take(Haste::Patient);
    assert!(!turns.is_wanted());
}

#[test]
fn one_at_a_time() {
    let turns = Turns::default();
    let inside = AtomicUsize::new(0);
    thread::scope(|scope| {
        for haste in [Haste::Urgent, Haste::Patient, Haste::Urgent, Haste::Patient] {
            let (turns, inside) = (&turns, &inside);
            scope.spawn(move || {
                for _ in 0..500 {
                    turns.take(haste);
                    assert_eq!(inside.fetch_add(1, Ordering::Relaxed), 0);
                    thread::yield_now();
                    inside.fetch_sub(1, Ordering::Relaxed);
                    turns.give_back();
                }
            });
        }
    });
}

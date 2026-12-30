// SPDX-License-Identifier: GPL-3.0-or-later
//! Whose turn it is to write a file.
//!
//! SQLite lets one connection write and has the others try again after a while, at random. So who writes much keeps out the others.
//! Here they stand in line.
use crate::database::turn;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread::{self, ThreadId},
};

/// So many urgent ones go before a patient one that waits.
const MOST_BEFORE_A_PATIENT_ONE: u32 = 100;

/// Who goes first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Haste {
    /// It writes little, and somebody waits for it.
    Urgent,
    /// It writes much, a part in each turn.
    Patient,
}

/// The threads that want to write one file.
#[derive(Default)]
pub(crate) struct Turns {
    line: Mutex<Line>,
    has_moved: Condvar,
    urgent_ones: AtomicUsize,
}

#[derive(Default)]
struct Line {
    taken_by: Option<ThreadId>,
    next_number: u64,
    urgent: VecDeque<u64>,
    patient: VecDeque<u64>,
    /// How many urgent ones went since the first of the patient ones waits.
    went_before: u32,
}

impl Line {
    fn first(&self) -> Option<Haste> {
        match (self.urgent.is_empty(), self.patient.is_empty()) {
            (true, true) => None,
            (true, false) => Some(Haste::Patient),
            (false, false) if self.went_before >= MOST_BEFORE_A_PATIENT_ONE => Some(Haste::Patient),
            (false, _) => Some(Haste::Urgent),
        }
    }

    fn of(&mut self, haste: Haste) -> &mut VecDeque<u64> {
        match haste {
            Haste::Urgent => &mut self.urgent,
            Haste::Patient => &mut self.patient,
        }
    }

    fn must_wait(&mut self, haste: Haste, number: u64) -> bool {
        self.taken_by.is_some()
            || self.first() != Some(haste)
            || self.of(haste).front() != Some(&number)
    }
}

impl Turns {
    /// Waits for the turn, which the thread MUST give back. Who has it already would wait for itself.
    pub(crate) fn take(&self, haste: Haste) {
        let mut line = turn(&self.line);
        let number = line.next_number;
        line.next_number += 1;
        line.of(haste).push_back(number);
        let one = usize::from(haste == Haste::Urgent);
        self.urgent_ones.fetch_add(one, Ordering::Relaxed);
        let mut line = self
            .has_moved
            .wait_while(line, |line| line.must_wait(haste, number))
            .unwrap_or_else(PoisonError::into_inner);
        self.urgent_ones.fetch_sub(one, Ordering::Relaxed);
        line.of(haste).pop_front();
        line.taken_by = Some(thread::current().id());
        line.went_before = match haste {
            Haste::Urgent if !line.patient.is_empty() => line.went_before + 1,
            _ => 0,
        };
    }

    pub(crate) fn give_back(&self) {
        turn(&self.line).taken_by = None;
        self.has_moved.notify_all();
    }

    /// As [`Turns::take`], and the turn ends with the value. `None` if the thread has the turn already.
    pub(crate) fn turn(self: &Arc<Self>, haste: Haste) -> Option<Turn> {
        if turn(&self.line).taken_by == Some(thread::current().id()) {
            return None;
        }
        self.take(haste);
        Some(Turn(Arc::clone(self)))
    }

    /// Whether an urgent one waits. A patient one should end its turn then.
    pub(crate) fn is_wanted(&self) -> bool {
        self.urgent_ones.load(Ordering::Relaxed) > 0
    }
}

/// The turn of a thread.
pub(crate) struct Turn(Arc<Turns>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.give_back();
    }
}

#[cfg(test)]
mod tests;

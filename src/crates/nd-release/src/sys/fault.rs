// SPDX-License-Identifier: GPL-3.0-or-later

//! Stops or fails the store at a chosen change of the disk.

use rustix::io::Errno;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

#[derive(Clone, Copy)]
pub enum Mode {
    /// Ends the work on the spot, as if the process were killed: nothing in the crate runs on unwinding.
    Crash,
    Error(Errno),
    /// From here on nothing that takes space succeeds.
    Full,
}

thread_local! {
    static PLAN: Cell<Option<(usize, Mode)>> = const { Cell::new(None) };
    static MEANWHILE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

struct Crashed;

pub fn point() -> rustix::io::Result<()> {
    match PLAN.get() {
        None | Some((0, Mode::Full)) => Ok(()),
        Some((0, mode)) => {
            PLAN.set(None);
            match mode {
                Mode::Error(errno) => Err(errno),
                _ => resume_unwind(Box::new(Crashed)),
            }
        }
        Some((n, mode)) => {
            PLAN.set(Some((n - 1, mode)));
            Ok(())
        }
    }
}

pub fn space() -> rustix::io::Result<()> {
    match PLAN.get() {
        Some((0, Mode::Full)) => Err(Errno::NOSPC),
        _ => point(),
    }
}

/// Does something once, the next time that another process could.
pub fn when_possible(work: impl FnOnce() + 'static) {
    MEANWHILE.set(Some(Box::new(work)));
}

pub fn meanwhile() {
    if let Some(work) = MEANWHILE.take() {
        work();
    }
}

pub enum Outcome<T> {
    /// The work ended before the fault was due.
    Finished(T),
    Crashed,
    Failed(T),
}

/// Does some work with a fault before its change number `n`.
pub fn inject<T>(n: usize, mode: Mode, work: impl FnOnce() -> T) -> Outcome<T> {
    PLAN.set(Some((n, mode)));
    let result = catch_unwind(AssertUnwindSafe(work));
    let left = PLAN.take();
    let unused = left.is_some_and(|(n, mode)| n > 0 || !matches!(mode, Mode::Full));
    match result {
        Ok(value) if unused => Outcome::Finished(value),
        Ok(value) => Outcome::Failed(value),
        Err(payload) if payload.is::<Crashed>() => Outcome::Crashed,
        Err(payload) => resume_unwind(payload),
    }
}

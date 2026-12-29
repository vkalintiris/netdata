// SPDX-License-Identifier: GPL-3.0-or-later
//! Tells whoever writes a large answer when to stop: the client left, the time is over, or there is no memory for it.

use std::cell::{Cell, RefCell};

use nd_http::Room;

use crate::call::{Caller, Control};
use crate::error::ApiError;

/// Steps, and bytes, between two looks at the client, which cost a system call.
const STEPS: u32 = 64;
const BYTES: usize = 256 * 1024;

/// For the loops that write an answer. They ask [`Watch::more`] at each step and just stop when it says no;
/// [`Watch::finish`] makes the error of the unfinished answer.
pub struct Watch<'a> {
    control: Control<'a>,
    room: Room,
    steps: Cell<u32>,
    looked: Cell<usize>,
    /// Memory besides what is being written.
    besides: Cell<usize>,
    failed: RefCell<Option<ApiError>>,
}

impl<'a> Watch<'a> {
    pub fn new(caller: &Caller<'a>) -> Self {
        Self {
            control: caller.control,
            room: caller.room.clone(),
            steps: Cell::new(0),
            looked: Cell::new(0),
            besides: Cell::new(0),
            failed: RefCell::new(None),
        }
    }

    /// Counts memory that the answer needs besides its text, for as long as the request runs.
    pub fn besides(&self, bytes: usize) {
        self.besides.set(self.besides.get().saturating_add(bytes));
        self.look(0);
    }

    /// Whether to go on, now that `written` bytes are there. Once `false`, always `false`.
    pub fn more(&self, written: usize) -> bool {
        let steps = self.steps.get() + 1;
        self.steps.set(steps);
        if steps >= STEPS || written.saturating_sub(self.looked.get()) >= BYTES {
            self.look(written);
        }
        self.failed.borrow().is_none()
    }

    fn look(&self, written: usize) {
        self.steps.set(0);
        self.looked.set(written);
        if self.failed.borrow().is_some() {
            return;
        }
        let failed = if self.room.grow(self.besides.get().saturating_add(written)) {
            self.control.check().err()
        } else {
            Some(ApiError::busy())
        };
        *self.failed.borrow_mut() = failed;
    }

    /// `answer`, unless it was given up.
    pub fn finish<T>(self, answer: T) -> Result<T, ApiError> {
        self.failed.into_inner().map_or(Ok(answer), Err)
    }
}

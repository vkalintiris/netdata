// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Agent hears of this crate. The tests have a listener of their own in its place.
#[cfg(not(test))]
pub(crate) use agent::*;
#[cfg(test)]
pub(crate) use listener::*;
pub(crate) use netdata_agent::statistics::SqlCounts;

#[cfg(not(test))]
mod agent {
    use netdata_agent::log::{Journal, Priority, line};

    pub(crate) use netdata_agent::{
        clock::monotonic_us, retention::are_empty, statistics::count_sql,
    };

    pub(crate) fn debug(text: &str) {
        line(Journal::Daemon, Priority::Debug, text.as_bytes());
    }

    /// Seconds since 1970.
    pub(crate) fn time_of_day_s() -> i64 {
        (netdata_agent::clock::time_of_day_us() / 1_000_000).cast_signed()
    }

    pub(crate) fn error(text: &str) {
        line(Journal::Daemon, Priority::Error, text.as_bytes());
    }

    pub(crate) fn info(text: &str) {
        line(Journal::Daemon, Priority::Info, text.as_bytes());
    }

    pub(crate) fn warning(text: &str) {
        line(Journal::Daemon, Priority::Warning, text.as_bytes());
    }
}

#[cfg(test)]
pub(crate) mod listener {
    use super::SqlCounts;
    use std::cell::{Cell, RefCell};

    /// What the storage engine says of these metrics: whether each has no samples.
    pub(crate) type AreEmpty = Box<dyn FnMut(&[[u8; 16]]) -> Vec<bool>>;

    thread_local! {
        pub(crate) static ERRORS: RefCell<Vec<String>> = RefCell::default();
        pub(crate) static WARNINGS: RefCell<Vec<String>> = RefCell::default();
        pub(crate) static COUNTS: RefCell<SqlCounts> = RefCell::default();
        pub(crate) static NOW_US: Cell<u64> = const { Cell::new(1) };
        pub(crate) static TIME_OF_DAY_S: Cell<i64> = const { Cell::new(1_700_000_000) };
        pub(crate) static ARE_EMPTY: RefCell<Option<AreEmpty>> = const { RefCell::new(None) };
    }

    pub(crate) fn are_empty(metrics: &[[u8; 16]]) -> Vec<bool> {
        ARE_EMPTY.with_borrow_mut(|answer| answer.as_mut().expect("an answer")(metrics))
    }

    pub(crate) fn debug(_: &str) {}

    pub(crate) fn error(text: &str) {
        ERRORS.with_borrow_mut(|errors| errors.push(text.into()));
    }

    pub(crate) fn info(_: &str) {}

    pub(crate) fn warning(text: &str) {
        WARNINGS.with_borrow_mut(|warnings| warnings.push(text.into()));
    }

    pub(crate) fn count_sql(counts: &SqlCounts) {
        COUNTS.with_borrow_mut(|all| {
            all.ok += counts.ok;
            all.failed += counts.failed;
            all.busy += counts.busy;
            all.locked += counts.locked;
            all.rows += counts.rows;
        });
    }

    pub(crate) fn monotonic_us() -> u64 {
        NOW_US.get()
    }

    pub(crate) fn time_of_day_s() -> i64 {
        TIME_OF_DAY_S.get()
    }
}

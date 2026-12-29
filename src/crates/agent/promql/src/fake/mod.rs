// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/fake at 5e09cda807, rewritten over the traits of this crate.
//! A small in-memory catalogue and storage engine for tests.
//!
//! ```
//! use nd_promql::{catalogue::{Catalogue, Host, HostEntry}, fake::Fake};
//!
//! let fake = Fake::start();
//! let chart = fake.host("guid").context("system.cpu").instance("cpu0");
//! chart.set_labels(&[("core", "0")]);
//! let metric = chart.metric("user").set_counter(true);
//! metric.set_samples(&[(100, Some(1.0)), (101, None), (102, Some(3.0))]);
//!
//! let host = fake.agent().host(b"guid").unwrap().open().unwrap();
//! assert!(host.context(b"system.cpu").is_some());
//! ```
//!
//! Each thread has its own data. The handles of a test are plain indices, so they can be copied into the actions of
//! [`Fake::before`]. Calls have the names of the C functions of the branch, which its tests count.
//!
//! A reader that is used in a way that the storage engine does not allow panics.
mod contexts;
mod hosts;
mod storage;

pub use contexts::{FakeContext, FakeInstance, FakeMetric, LabelState};
pub use hosts::{FakeHost, HostState};
pub use storage::{FakeReadGroup, FakeReader, FakeSeries, StoredPage, StoredSlot};

use contexts::{ContextData, InstanceData, MetricData};
use hosts::HostData;
use std::{cell::RefCell, collections::HashMap, marker::PhantomData};

thread_local!(static STATE: RefCell<State> = RefCell::default());

#[derive(Default)]
struct State {
    /// Objects are never taken out of these lists, so an index stays valid. A deleted one stays usable.
    hosts: Vec<HostData>,
    contexts: Vec<ContextData>,
    instances: Vec<InstanceData>,
    metrics: Vec<MetricData>,
    calls: HashMap<&'static str, usize>,
    actions: Vec<Action>,
    storage: storage::Storage,
}

struct Action {
    function: String,
    call: usize,
    run: Box<dyn FnOnce()>,
}

/// Works on the data of this thread. `work` must not call Rust code that uses the fake.
fn with<R>(work: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|state| work(&mut state.borrow_mut()))
}

/// What each call of the catalogue and of the storage engine does first.
fn enter(function: &'static str) {
    let action = with(|state| {
        let calls = state.calls.entry(function).or_default();
        *calls += 1;
        let due = |action: &mut Action| action.function == function && action.call == *calls;
        state.actions.extract_if(.., due).next()
    });
    if let Some(action) = action {
        (action.run)();
    }
}

/// Counts a call of a thread that may have no data.
#[cfg(test)]
pub(crate) fn count(function: &'static str) {
    enter(function);
}

/// The data of this thread, as [`Catalogue`](crate::catalogue::Catalogue) and
/// [`PageStore`](crate::storage::PageStore).
#[derive(Clone, Copy)]
pub struct FakeAgent(PhantomData<*mut u8>);

/// The data of this thread. There is one at a time.
pub struct Fake(PhantomData<*mut u8>);

impl Fake {
    /// Starts with no data.
    pub fn start() -> Self {
        // The old data is dropped after the borrow ends.
        let old = with(std::mem::take);
        drop(old);
        Self(PhantomData)
    }

    pub fn agent(&self) -> FakeAgent {
        FakeAgent(PhantomData)
    }

    /// The host with this GUID. It is added, ready and empty, when there is none.
    pub fn host(&self, guid: &str) -> FakeHost {
        FakeHost::find_or_add(guid)
    }

    /// How often a call was made so far.
    pub fn calls(&self, function: &str) -> usize {
        with(|state| state.calls.get(function).copied().unwrap_or(0))
    }

    /// Runs `action` once, at the start of a coming call: 1 is the next one. This is how something happens in the middle of
    /// a walk.
    pub fn before(&self, function: &str, call: usize, action: impl FnOnce() + 'static) {
        let call = self.calls(function) + call;
        with(|state| {
            state.actions.push(Action {
                function: function.to_owned(),
                call,
                run: Box::new(action),
            });
        });
    }
}

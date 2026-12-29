// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/fake/hosts.rs at 5e09cda807.
//! The hosts of the fake.
use super::{FakeAgent, FakeContext, contexts::WalkList, enter, with};
use crate::catalogue::{Catalogue, Host, HostEntry, Label, Labels, Text, Unavailable};
use std::rc::Rc;

/// Whether a host can be opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostState {
    /// Yes.
    Ready,
    /// Not now: something tries to remove it.
    Busy,
    /// Its contexts are loading.
    Loading,
    /// Its contexts could not be loaded.
    LoadFailed,
}

pub(super) struct HostData {
    guid: Text,
    name: Text,
    labels: Labels,
    state: HostState,
    deleted: bool,
    pub(super) contexts: Vec<usize>,
    /// Each open handle of the host has a clone.
    pins: Rc<()>,
}

/// A host of the fake.
#[derive(Clone, Copy)]
pub struct FakeHost(usize);

impl FakeHost {
    pub(super) fn find_or_add(guid: &str) -> Self {
        with(|state| {
            let found = |host: &HostData| !host.deleted && host.guid.as_bytes() == guid.as_bytes();
            let at = state.hosts.iter().position(found).unwrap_or_else(|| {
                state.hosts.push(HostData {
                    guid: guid.into(),
                    name: Text::default(),
                    labels: Vec::new(),
                    state: HostState::Ready,
                    deleted: false,
                    contexts: Vec::new(),
                    pins: Rc::new(()),
                });
                state.hosts.len() - 1
            });
            Self(at)
        })
    }

    /// The context with this id. It is added when the host does not have it.
    pub fn context(self, id: &str) -> FakeContext {
        FakeContext::find_or_add(self.0, id)
    }

    /// Changes the hostname, which is empty at first.
    pub fn set_name(self, text: &str) -> Self {
        self.change(|host| host.name = text.into())
    }

    /// Replaces all labels.
    pub fn set_labels(self, pairs: &[(&str, &str)]) -> Self {
        self.change(|host| host.labels = labels(pairs))
    }

    /// Changes whether the host can be opened. This does not touch who has it open.
    pub fn set_state(self, new: HostState) -> Self {
        self.change(|host| host.state = new)
    }

    /// Removes the host, unless somebody has it open: then nothing happens and the result is false.
    pub fn remove(self) -> bool {
        with(|state| {
            let host = &mut state.hosts[self.0];
            let free = Rc::strong_count(&host.pins) == 1;
            if free {
                host.deleted = true;
            }
            free
        })
    }

    fn change(self, change: impl FnOnce(&mut HostData)) -> Self {
        with(|state| change(&mut state.hosts[self.0]));
        self
    }
}

pub(super) fn labels(pairs: &[(&str, &str)]) -> Labels {
    let label = |&(name, value): &(&str, &str)| {
        assert!(!name.is_empty(), "a label has a name");
        Label {
            name: name.into(),
            value: value.into(),
        }
    };
    pairs.iter().map(label).collect()
}

pub struct EntryHandle {
    at: usize,
    guid: Text,
}

impl EntryHandle {
    fn new(at: usize) -> Self {
        let guid = with(|state| state.hosts[at].guid.clone());
        Self { at, guid }
    }
}

#[derive(Clone)]
pub struct HostHandle {
    pub(super) at: usize,
    guid: Text,
    _pin: Rc<()>,
}

impl Catalogue for FakeAgent {
    type HostEntry = EntryHandle;
    type Host = HostHandle;
    type Context = super::contexts::ContextHandle;
    type Instance = super::contexts::InstanceHandle;
    type Metric = super::contexts::MetricHandle;
    type InstanceKey = usize;

    fn hosts(&self) -> Box<dyn Iterator<Item = EntryHandle>> {
        let all = WalkList::new("nd_agent_host_entry_next", |state, at| {
            (at < state.hosts.len()).then(|| (at, !state.hosts[at].deleted))
        });
        Box::new(all.map(EntryHandle::new))
    }

    fn host(&self, guid: &[u8]) -> Option<EntryHandle> {
        enter("rrdhost_find_and_acquire");
        let found = with(|state| {
            let found = |host: &HostData| !host.deleted && host.guid.as_bytes() == guid;
            state.hosts.iter().position(found)
        });
        found.map(EntryHandle::new)
    }
}

impl HostEntry<FakeAgent> for EntryHandle {
    fn guid(&self) -> &[u8] {
        &self.guid
    }

    fn open(&self) -> Result<HostHandle, Unavailable> {
        enter("nd_agent_host_pin");
        with(|state| {
            let host = &state.hosts[self.at];
            match host.state {
                _ if host.deleted => Err(Unavailable::Gone),
                HostState::Busy | HostState::Loading => Err(Unavailable::Busy),
                HostState::LoadFailed => Err(Unavailable::LoadFailed),
                HostState::Ready => Ok(HostHandle {
                    at: self.at,
                    guid: self.guid.clone(),
                    _pin: host.pins.clone(),
                }),
            }
        })
    }
}

impl Host<FakeAgent> for HostHandle {
    fn guid(&self) -> &[u8] {
        &self.guid
    }

    fn name(&self) -> Text {
        enter("nd_agent_host_name");
        with(|state| state.hosts[self.at].name.clone())
    }

    fn labels(&self) -> Labels {
        enter("nd_agent_host_labels");
        with(|state| state.hosts[self.at].labels.clone())
    }

    fn context(&self, id: &[u8]) -> Option<super::contexts::ContextHandle> {
        enter("nd_agent_context_find");
        super::contexts::find(self, id)
    }

    fn contexts(&self) -> Box<dyn Iterator<Item = super::contexts::ContextHandle>> {
        super::contexts::all(self.clone())
    }
}

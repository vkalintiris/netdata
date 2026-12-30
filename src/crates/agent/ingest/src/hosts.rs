// SPDX-License-Identifier: GPL-3.0-or-later
//! Hosts: virtual nodes that a plugin defines and selects, their staleness, and host labels.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model::{Host, HostError, LabelSource, Labels};
use nd_plugin_proto::Words;
use nd_plugin_proto::command::{DefineLabel, HostLabel, MachineGuid};
use nd_system_info::SYSTEM_FIELDS;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::Outward;
use crate::cache::HostCache;
use crate::define::{add_label, label_source};
use crate::session::{Peer, Selected, Session, Stop, broken};

/// How often we look for stale nodes when none says how long it may be silent.
const STALE_CHECK_EVERY: u32 = 60;
/// As `IS_VIRTUAL_HOST_OS()`.
const VIRTUAL_HOST_OS: &str = "Netdata Virtual Host 1.0";

/// A `HOST_DEFINE` that waits for its `HOST_DEFINE_END`.
pub(crate) struct Definition {
    guid: MachineGuid,
    hostname: String,
    labels: Option<Labels>,
    stale_after: u32,
}

struct Vnode {
    host: Arc<Host>,
    last_seen: Seconds,
    /// Zero: it never goes stale.
    stale_after: u32,
}

/// The virtual nodes that one plugin feeds.
#[derive(Default)]
pub(crate) struct Vnodes {
    known: FxHashMap<Uuid, Vnode>,
    next_check: Seconds,
}

impl Vnodes {
    pub fn release_all(&mut self) {
        for vnode in self.known.values() {
            vnode.host.release_virtual();
        }
        self.known.clear();
    }

    /// Takes offline the nodes that were silent for too long.
    fn release_stale(&mut self, now: Seconds) {
        if self.next_check > now {
            return;
        }
        let mut shortest = 0;
        for vnode in self.known.values().filter(|v| v.stale_after != 0) {
            if shortest == 0 || vnode.stale_after < shortest {
                shortest = vnode.stale_after;
            }
            if vnode.host.is_virtual() && now - vnode.last_seen >= Seconds::from(vnode.stale_after)
            {
                tracing::info!(host = %&*vnode.host.info().hostname, "the virtual node is stale");
                vnode.host.release_virtual();
            }
        }
        if shortest == 0 {
            shortest = STALE_CHECK_EVERY;
        }
        self.next_check = now.saturating_add(shortest.into());
    }
}

/// As the configuration reads a boolean.
fn is_true(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
}

impl<O: Outward> Session<O> {
    /// Whether this line of a plugin may have to wait until a child lets a host go. That takes seconds, so such a line is
    /// not for a worker of the runtime.
    pub(crate) fn may_wait(&self, line: &[u8]) -> bool {
        // this is asked for every line, and nearly all are samples
        if !line.trim_ascii_start().starts_with(b"HOST") || self.parser.deferred().is_some() {
            return false;
        }
        let mut words = Words::pluginsd(line);
        let guid = match words.next() {
            Some(b"HOST_DEFINE_END") => self.definition.as_ref().map(|d| d.guid),
            Some(b"HOST") => words.next().and_then(MachineGuid::parse),
            _ => None,
        };
        // a virtual node has no child
        guid.and_then(|guid| self.hosts.by_guid(&Uuid::from_bytes(guid.0)))
            .is_some_and(|host| !host.is_localhost && !host.is_virtual())
    }

    pub(crate) fn host_define(&mut self, guid: MachineGuid, hostname: &[u8]) -> Result<(), Stop> {
        if self.definition.is_some() {
            return Err(broken("HOST_DEFINE inside HOST_DEFINE"));
        }
        self.definition = Some(Definition {
            guid,
            hostname: String::from_utf8_lossy(hostname).into_owned(),
            labels: None,
            stale_after: 0,
        });
        Ok(())
    }

    pub(crate) fn host_define_label(&mut self, line: &DefineLabel<'_>) -> Result<(), Stop> {
        let definition = self
            .definition
            .as_mut()
            .ok_or(broken("HOST_LABEL without HOST_DEFINE"))?;
        add_label(
            &mut definition.labels,
            line.name,
            line.value,
            LabelSource::CONFIG,
        );
        if let Some(seconds) = line.node_stale_after_seconds {
            definition.stale_after = seconds;
        }
        Ok(())
    }

    pub(crate) fn host_define_end(&mut self) -> Result<(), Stop> {
        let definition = self
            .definition
            .take()
            .ok_or(broken("HOST_DEFINE_END without HOST_DEFINE"))?;
        let (_, now) = self.now();
        let guid = definition.guid.to_string();
        let labels = definition.labels.unwrap_or_default();
        let defined = self
            .hosts
            .define_virtual_node(&guid, &definition.hostname, &labels, now);
        let host = match defined {
            Ok(host) => host,
            Err(HostError::InvalidMachineGuid) => {
                return Err(broken("the machine GUID cannot be used"));
            }
            // The node has the GUID of this daemon: it is collected here. C also gives this host the name and labels of
            // the node, which nobody who set up a node would expect of their machine.
            Err(HostError::Local) => {
                let local = self.hosts.localhost().ok_or(Stop::Retry)?;
                if !self.said_local_vnode {
                    self.said_local_vnode = true;
                    tracing::warn!(
                        hostname = %definition.hostname,
                        "the virtual node has the GUID of this daemon: its charts go to this host, which keeps its \
                         name and labels"
                    );
                }
                return self.select(local);
            }
            // a child that had the host did not go in time
            Err(
                error @ (HostError::Online
                | HostError::Busy
                | HostError::Archived
                | HostError::Unconnected),
            ) => {
                tracing::warn!(?error, "cannot take the virtual node: retrying later");
                return Err(Stop::Retry);
            }
        };
        let stale_after = definition.stale_after;
        if stale_after != 0 {
            let next = now.saturating_add(stale_after.into());
            self.vnodes.next_check = self.vnodes.next_check.min(next);
        }
        self.vnodes.known.insert(
            host.machine_guid,
            Vnode {
                host: host.clone(),
                last_seen: now,
                stale_after,
            },
        );
        self.select(host)
    }

    /// Makes `host` the one that the next lines are for.
    fn select(&mut self, host: Arc<Host>) -> Result<(), Stop> {
        self.leave_chart();
        self.pin = if host.is_localhost {
            None
        } else {
            Some(host.pin().ok_or(Stop::Retry)?)
        };
        let known = self
            .selected
            .iter()
            .position(|s| s.host.machine_guid == host.machine_guid);
        self.current = match known {
            Some(at) => {
                if let Some(selected) = self.selected.get_mut(at)
                    && !Arc::ptr_eq(&selected.host, &host)
                {
                    *selected = Selected {
                        host,
                        cache: HostCache::default(),
                    };
                }
                at
            }
            None => {
                self.selected.push(Selected {
                    host,
                    cache: HostCache::default(),
                });
                self.selected.len() - 1
            }
        };
        Ok(())
    }

    pub(crate) fn select_host(&mut self, guid: Option<MachineGuid>) -> Result<(), Stop> {
        let (_, now) = self.now();
        let Some(guid) = guid else {
            self.leave_chart();
            self.pin = None;
            self.current = 0;
            self.vnodes.release_stale(now);
            return Ok(());
        };
        let guid = Uuid::from_bytes(guid.0);
        let host = self
            .hosts
            .by_guid(&guid)
            .ok_or(broken("HOST of a machine GUID that nobody defined"))?;
        if host.flags().contains(nd_model::HostFlags::ARCHIVED) {
            return Err(Stop::Retry);
        }
        self.select(host.clone())?;
        if let Some(vnode) = self.vnodes.known.get_mut(&guid) {
            vnode.last_seen = now;
            vnode.host = host.clone();
            if let Some(pin) = &self.pin
                && !host.is_virtual()
            {
                pin.claim_virtual(now).map_err(|_| Stop::Retry)?;
                tracing::info!(host = %&*host.info().hostname, "the virtual node is back");
            }
        }
        Ok(())
    }

    pub(crate) fn host_label(&mut self, line: &HostLabel<'_>) {
        add_label(
            &mut self.host_labels,
            line.name,
            &line.value,
            label_source(line.source),
        );
    }

    /// `OVERWRITE`: the labels sent since the last one replace those of the host.
    pub(crate) fn overwrite(&mut self) {
        let new = self.host_labels.take().unwrap_or_default();
        let host = self.host();
        // a plugin does not own what was detected of this machine
        if !host.is_localhost {
            let info = host.info().clone();
            let old = host.labels().clone();
            let all = matches!(self.peer, Peer::Plugin { .. }) && &*info.os == VIRTUAL_HOST_OS;
            let mut system = (*info.system).clone();
            let mut changed = false;
            for field in &SYSTEM_FIELDS {
                let Some(label) = field.label.filter(|_| all || field.runtime) else {
                    continue;
                };
                let value = new.get(label);
                if value.is_some() || old.get(label).is_some() {
                    changed |= system.set(field.field, value.map(|v| &**v));
                }
            }
            if changed {
                host.set_system(system);
            }
        }
        host.change_labels(|known| {
            known.replace_all(&new);
        });
        let ephemeral = host
            .labels()
            .get("_is_ephemeral")
            .is_some_and(|v| is_true(v));
        host.set_ephemeral(ephemeral);
        let info = host.info().clone();
        host.change_labels(|known| {
            for (name, value) in [("_os", &info.os), ("_hostname", &info.hostname)] {
                if known.get(name).is_none() {
                    known.add(name, &**value, LabelSource::AUTO);
                }
            }
        });
    }
}

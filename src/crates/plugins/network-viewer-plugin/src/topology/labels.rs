// SPDX-License-Identifier: GPL-3.0-or-later
//! The labels of actors: what a person sees of an actor, and finds it by.

use std::collections::HashMap;

use indexmap::IndexSet;

use super::{
    activity::{Instance, cut},
    graph::{Actor, What},
    options::Grouping,
};
use crate::{
    cgroup::{Cgroup, FIELDS, Placement},
    system,
};

const OURS: &str = "network-connections";
/// The source of the labels that containers and pods bring with them.
const OF_CGROUPS: &str = "cgroups";

/// What a label is to its actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Attribute,
    Identity,
    Metadata,
    Metric,
    /// As its container has it.
    Label,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Attribute => "attribute",
            Self::Identity => "identity",
            Self::Metadata => "metadata",
            Self::Metric => "metric",
            Self::Label => "label",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Label {
    pub actor: usize,
    pub key: String,
    pub value: String,
    pub source: &'static str,
    pub kind: Kind,
}

/// Each label once.
#[derive(Default)]
pub struct Labels(IndexSet<Label>);

impl Labels {
    pub fn iter(&self) -> impl Iterator<Item = &Label> + Clone {
        self.0.iter()
    }
    pub fn into_rows(self) -> Vec<Label> {
        self.0.into_iter().collect()
    }

    /// Empty values are not labels.
    fn add(&mut self, actor: usize, key: &str, value: &str, source: &'static str, kind: Kind) {
        if !key.is_empty() && !value.is_empty() {
            self.0.insert(Label {
                actor,
                key: key.into(),
                value: cut(value).into(),
                source,
                kind,
            });
        }
    }

    /// What the actor is, once all its sockets are counted.
    pub fn describe(&mut self, index: usize, actor: &Actor<'_>) {
        use Kind::{Attribute, Identity, Metadata, Metric};
        let mut add = |key, value: &str, kind| self.add(index, key, value, OURS, kind);
        add("display_name", &actor.display_name, Attribute);
        add("type", actor.kind, Metadata);
        match &actor.what {
            What::Host { addresses } => {
                if let Some(host) = actor.host {
                    add("hostname", &host.name, Identity);
                    add("machine_guid", &host.machine_guid, Identity);
                }
                add("local_ip_count", &addresses.to_string(), Metric);
            }
            What::Process(instance, _) => add("process", &instance.name, Identity),
            What::Name(name) => add("process", name, Identity),
            What::Group(placement) => add("container_name", &placement.container_name, Identity),
            What::Endpoint(ip) => {
                add("ip", &ip.to_string(), Identity);
                let space = local_sockets::AddressSpace::of(*ip);
                add("address_space", space.as_str(), Attribute);
            }
        }
        add("socket_count", &actor.sockets.to_string(), Metric);
    }

    /// What one of the processes of an actor adds.
    pub fn add_instance(
        &mut self,
        actor: usize,
        grouping: Grouping,
        instance: &Instance,
        placement: &Placement,
    ) {
        use Kind::{Attribute, Identity};
        let mut add = |key, value: &str, kind| self.add(actor, key, value, OURS, kind);
        if grouping == Grouping::Container {
            add("process", &instance.name, Attribute);
        }
        add("username", &instance.user, Attribute);
        add("cmdline", &instance.command_line, Attribute);
        add("namespace_type", instance.namespace_type, Attribute);
        add("local_ip", &instance.local.text(), Attribute);
        add("local_address_space", instance.local.space(), Attribute);
        // these two are the identity of an actor that is one process
        let kind = match grouping {
            Grouping::Pid => Identity,
            Grouping::Name | Grouping::Container => Attribute,
        };
        add("pid", &instance.process.pid.to_string(), kind);
        add("ppid", &instance.parent.to_string(), Attribute);
        if let Some(uid) = system::shown_uid(instance.process.uid) {
            add("uid", &uid.to_string(), Attribute);
        }
        add("net_ns_inode", &instance.namespace.to_string(), kind);

        if instance.process.pid == 0 {
            return;
        }
        for field in &FIELDS {
            // it is the identity of the actor already
            if field.id != "container_name" || grouping != Grouping::Container {
                add(field.id, (field.get)(placement), Attribute);
            }
        }
    }

    /// The labels of the container that the caller asked for.
    pub fn add_cgroup(&mut self, actor: usize, cgroup: &Cgroup, wanted: &nd_text::SimplePattern) {
        for (key, value) in &cgroup.labels {
            if wanted.matches(key) {
                self.add(actor, key, value, OF_CGROUPS, Kind::Label);
            }
        }
    }

    /// The keys of the labels that containers have, by the type of the actors.
    pub fn cgroup_keys<'a>(&'a self, actors: &[Actor<'_>]) -> HashMap<&'static str, Vec<&'a str>> {
        let mut keys: HashMap<_, Vec<&str>> = HashMap::new();
        for label in self.iter().filter(|label| label.kind == Kind::Label) {
            if let Some(actor) = actors.get(label.actor) {
                keys.entry(actor.kind).or_default().push(&label.key);
            }
        }
        for keys in keys.values_mut() {
            keys.sort_unstable();
            keys.dedup();
        }
        keys
    }
}

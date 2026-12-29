// SPDX-License-Identifier: GPL-3.0-or-later
//! The labels of a host: from the configuration, from the system, and those the daemon makes itself.

use std::{borrow::Cow, sync::Arc};

use nd_system_info::{SYSTEM_FIELDS, SystemField, SystemInfo};

use crate::{Host, LabelSource, Labels};

/// What the labels of this host are made of, besides its description.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostLabels<'a> {
    /// The section `[host labels]`. Values may have environment variables: see [`expand_variables`].
    pub configured: &'a [(&'a str, &'a str)],
    /// None when Kubernetes did not answer: then the known ones stay.
    pub kubernetes: Option<&'a [(&'a str, &'a str)]>,
    pub is_parent: bool,
    pub has_unstable_connection: bool,
    /// The parents, as configured.
    pub streams_to: &'a str,
}

/// Labels that [`Host::reload_labels`] decides, whether they have a value or not.
const AUTOMATIC: [&str; 8] = [
    "_is_ephemeral",
    "_has_unstable_connection",
    "_is_parent",
    "_hostname",
    "_os",
    "_streams_to",
    "_timezone",
    "_abbrev_timezone",
];

/// Replaces `${NAME}` and `${NAME:-default}`. Everything else stays as it is, also a pattern without its end. The default
/// is taken for unset and empty variables and is not expanded.
pub fn expand_variables<'a>(
    text: &'a str,
    variable: impl Fn(&str) -> Option<String>,
) -> Cow<'a, str> {
    if !text.contains("${") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, pattern)) = rest.split_once("${") {
        out.push_str(before);
        let Some((inside, after)) = pattern.split_once('}') else {
            out.push_str("${");
            rest = pattern;
            break;
        };
        let (name, default) = inside.split_once(":-").unwrap_or((inside, ""));
        match variable(name).filter(|value| !name.is_empty() && !value.is_empty()) {
            Some(value) => out.push_str(&value),
            None => out.push_str(default),
        }
        rest = after;
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn add_system(labels: &mut Labels, system: &SystemInfo) {
    for field in &SYSTEM_FIELDS {
        if let Some((label, value)) = field.label.zip(system.get(field.field)) {
            labels.add(label, value, LabelSource::AUTO);
        }
    }
    if labels.get("_os_name").is_none()
        && let Some(name) = system.get(SystemField::HostOsName)
    {
        labels.add("_os_name", name, LabelSource::AUTO);
    }
}

fn is_of_system(name: &str) -> bool {
    name == "_os_name" || SYSTEM_FIELDS.iter().any(|field| field.label == Some(name))
}

fn yes_or_no(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

impl Host {
    /// Makes all labels anew that come from the configuration, the system and the daemon. Those that others set stay, and
    /// labels of Netdata Cloud win. Returns whether anything changed.
    pub fn reload_labels(
        self: &Arc<Self>,
        from: &HostLabels<'_>,
        variable: impl Fn(&str) -> Option<String>,
    ) -> bool {
        let info = self.info().clone();
        let mut wanted = Labels::default();
        for (name, value) in from.configured {
            let value = expand_variables(value, &variable);
            wanted.add(name, &*value, LabelSource::CONFIG);
        }
        for (name, value) in from.kubernetes.unwrap_or_default() {
            wanted.add(name, value, LabelSource::K8S);
        }
        add_system(&mut wanted, &info.system);
        let ephemeral = yes_or_no(info.ephemeral);
        wanted.add("_is_ephemeral", ephemeral, LabelSource::CONFIG);
        for (name, value) in [
            (
                "_has_unstable_connection",
                yes_or_no(from.has_unstable_connection),
            ),
            ("_is_parent", yes_or_no(from.is_parent)),
            ("_hostname", &info.hostname),
            ("_os", &info.os),
            ("_timezone", &info.timezone),
            ("_abbrev_timezone", &info.abbreviated_timezone),
        ] {
            wanted.add(name, value, LabelSource::AUTO);
        }
        if !from.streams_to.is_empty() {
            wanted.add("_streams_to", from.streams_to, LabelSource::AUTO);
        }

        let owns = |name: &str, source: LabelSource| {
            source.contains(LabelSource::CONFIG)
                || (source.contains(LabelSource::K8S) && from.kubernetes.is_some())
                || AUTOMATIC.contains(&name)
                || is_of_system(name)
        };
        self.change_labels(|known| {
            let cloud: Vec<_> = known
                .iter()
                .filter(|label| label.source.contains(LabelSource::ACLK))
                .cloned()
                .collect();
            let mut wanted = wanted.clone();
            for label in cloud {
                wanted.set(&label.name, &label.value, label.source);
            }
            known.replace_subset(&wanted, owns);
        })
    }

    /// The system was looked at again: its description and its labels follow. Returns whether anything changed.
    pub fn set_system(self: &Arc<Self>, system: SystemInfo) -> bool {
        let system = Arc::new(system);
        let info_changed = self.change_info(|info| info.system = system.clone());
        let mut wanted = Labels::default();
        add_system(&mut wanted, &system);
        let labels_changed = self.change_labels(|known| {
            known.replace_subset(&wanted, |name, _| is_of_system(name));
        });
        info_changed || labels_changed
    }

    /// Children came or went.
    pub fn set_is_parent(self: &Arc<Self>, is_parent: bool) -> bool {
        let value = yes_or_no(is_parent);
        self.change_labels(|labels| labels.set("_is_parent", value, LabelSource::AUTO))
    }

    /// An ephemeral host is deleted some time after it disconnected.
    pub fn set_ephemeral(self: &Arc<Self>, ephemeral: bool) -> bool {
        let info_changed = self.change_info(|info| info.ephemeral = ephemeral);
        let value = yes_or_no(ephemeral);
        let label_changed =
            self.change_labels(|labels| labels.set("_is_ephemeral", value, LabelSource::CONFIG));
        info_changed || label_changed
    }
}

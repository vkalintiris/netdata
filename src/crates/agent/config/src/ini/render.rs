// SPDX-License-Identifier: GPL-3.0-or-later
//! The text of a file: every option the daemon knows, with notes about the ones that are not as the daemon would
//! have them.

use std::fmt::Write;

use super::{Config, Entry, Section};

const NETDATA_CONF_HEADER: &str = "# netdata configuration
#
# You can download the latest version of this file, using:
#
#  wget -O /etc/netdata/netdata.conf http://localhost:19999/netdata.conf
# or
#  curl -o /etc/netdata/netdata.conf http://localhost:19999/netdata.conf
#
# You can uncomment and change any of the options below.
# The value shown in the commented settings, is the default value.
#

# global netdata configuration
";

const HOST_LABELS: &str = "host labels";

/// Where a section goes. Sections of the same rank stay in the order they appeared.
fn rank(section: &str) -> u8 {
    const FIRST: [&str; 11] = [
        "global",
        "db",
        "directories",
        "logs",
        "environment variables",
        HOST_LABELS,
        "sqlite",
        "cloud",
        "ml",
        "health",
        "web",
    ];
    const LAST: [&str; 4] = ["registry", "pulse", "plugins", "statsd"];
    let position = |list: &[&str]| list.iter().position(|s| *s == section).map(|i| i as u8);
    if let Some(i) = position(&FIRST) {
        i
    } else if let Some(i) = position(&LAST) {
        20 + i
    } else if section.starts_with("plugin:") {
        30
    } else {
        15
    }
}

fn section(out: &mut String, name: &str, options: &Section) -> std::fmt::Result {
    if options.is_empty() {
        return Ok(());
    }
    let used = options.values().any(|e| e.used);
    if !used {
        write!(out, "\n# section '{name}' is not used.")?;
    }
    writeln!(out, "\n[{name}]")?;
    for (option_name, entry) in options {
        option(out, name, option_name, entry, used)?;
    }
    Ok(())
}

fn option(
    out: &mut String,
    section: &str,
    name: &str,
    entry: &Entry,
    section_used: bool,
) -> std::fmt::Result {
    // a section nobody read is commented as a whole, not option by option
    if section_used {
        let unused = !entry.used;
        let default = entry
            .read_as
            .as_ref()
            .filter(|(d, _)| !d.is_empty() && (entry.loaded || entry.changed));
        if unused
            || entry.moved_from.is_some()
            || entry.reformatted_from.is_some()
            || default.is_some()
        {
            writeln!(out, "\n\t#| >>> [{section}].{name} <<<")?;
        }
        if unused {
            writeln!(out, "\t#| found in the config file, but is not used")?;
        }
        match (&entry.moved_from, &entry.reformatted_from) {
            (Some(old), Some(written)) => writeln!(out, "\t#| migrated from: {old} = {written}")?,
            (Some(old), None) => writeln!(out, "\t#| migrated from: {old}")?,
            (None, Some(written)) => writeln!(out, "\t#| reformatted from: {written}")?,
            (None, None) => {}
        }
        if let Some((default, datatype)) = default {
            writeln!(out, "\t#| datatype: {datatype}, default value: {default}")?;
        }
    }
    let comment = if entry.used && !entry.loaded && !entry.changed {
        "# "
    } else {
        ""
    };
    writeln!(out, "\t{comment}{name} = {}", entry.value)
}

impl Config {
    /// The file as text. `netdata_conf` adds what only netdata.conf has: its header, and an example in
    /// `[host labels]` when there are none.
    pub fn generate(&self, netdata_conf: bool) -> String {
        let inner = self.lock();
        let example: Section = [(
            "name".to_string(),
            Entry {
                value: "value".to_string(),
                used: true,
                ..Entry::default()
            },
        )]
        .into_iter()
        .collect();
        let labels = HOST_LABELS.to_string();

        let mut sections: Vec<_> = inner.sections.iter().collect();
        if netdata_conf && !inner.sections.contains_key(HOST_LABELS) {
            sections.push((&labels, &example));
        }
        sections.sort_by_key(|(name, _)| rank(name));

        let mut out = String::new();
        if netdata_conf {
            out.push_str(NETDATA_CONF_HEADER);
        }
        for (name, options) in sections {
            // writing into a String cannot fail
            let _ = section(&mut out, name, options);
        }
        out
    }
}

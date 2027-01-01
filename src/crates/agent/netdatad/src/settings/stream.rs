// SPDX-License-Identifier: GPL-3.0-or-later
//! stream.conf. The protocol reads the options of an end itself, from [`sections`]; here is what the daemon asks of the file.
//! What netdata.conf says of streaming is in [`db`](super::db) and [`web`](super::web).

use nd_config::sections::directories::Directories;
use nd_config::{Config, Facts};
use nd_stream_proto::conf::ConfSections;

/// stream.conf, that of the user or else the stock one.
pub fn load(directories: &Directories) -> Config {
    let stream = Config::new();
    if !stream.load(&directories.config.join("stream.conf"), false) {
        stream.load(&directories.stock_config.join("stream.conf"), false);
    }
    stream
}

pub fn with_role(mut facts: Facts, stream: &Config) -> Facts {
    facts.stream_parent = stream.stream_has_api_enabled();
    facts.stream_child = stream.get_bool("stream", "enabled", false);
    facts
}

/// stream.conf tells whether this agent is a parent or a child, which decides the default profile.
pub fn with_stream_role(facts: Facts, directories: &Directories) -> Facts {
    with_role(facts, &load(directories))
}

/// Where this agent sends to, empty for none.
pub fn destination(stream: &Config) -> String {
    stream.get("stream", "destination", "")
}

/// Whether it asks for dbengine, also when netdata.conf does not.
pub fn needs_dbengine(stream: &Config) -> bool {
    stream.stream_needs_dbengine()
}

/// The enabled API keys that are no UUIDs.
pub fn foreign_keys(stream: &Config) -> usize {
    stream.stream_api_keys_not_uuid()
}

const PATHS: [&str; 2] = ["CApath", "CAfile"];

/// The whole file, as the protocol reads it.
pub fn sections(stream: &Config) -> ConfSections {
    let mut all = ConfSections::new();
    for section in stream.section_names() {
        for (name, value) in stream.read_section(&section) {
            // the paths among the options, for a daemon whose root is not `/`
            let path = PATHS
                .contains(&&*name)
                .then(|| stream.lookup_path(&section, &name))
                .flatten();
            let path = path.as_ref().map(|path| path.to_string_lossy());
            all.set(&section, &name, path.as_deref().unwrap_or(&value));
        }
    }
    all
}

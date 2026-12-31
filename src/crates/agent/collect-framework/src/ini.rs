// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_config::{Config, OnDemand};

use crate::{Options, Toggle};

/// The options of an ini file, as `netdata.conf`.
pub struct IniOptions(pub Arc<Config>);

fn on_demand(toggle: Toggle) -> OnDemand {
    match toggle {
        Toggle::No => OnDemand::No,
        Toggle::Yes => OnDemand::Yes,
        Toggle::Auto => OnDemand::Auto,
    }
}

impl Options for IniOptions {
    fn text(&self, section: &str, name: &str, default: &str) -> String {
        self.0.get(section, name, default)
    }
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool {
        self.0.get_bool(section, name, default)
    }
    fn toggle(&self, section: &str, name: &str, default: Toggle) -> Toggle {
        match self.0.get_on_demand(section, name, on_demand(default)) {
            OnDemand::No => Toggle::No,
            OnDemand::Yes => Toggle::Yes,
            OnDemand::Auto => Toggle::Auto,
        }
    }
    fn number(&self, section: &str, name: &str, default: i64) -> i64 {
        self.0.get_number(section, name, default)
    }
    fn seconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.0.get_duration_seconds(section, name, default)
    }
    fn milliseconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.0.get_duration_ms(section, name, default)
    }
    fn exists(&self, section: &str, name: &str) -> bool {
        self.0.exists(section, name)
    }
    fn set_seconds(&self, section: &str, name: &str, value: i64) {
        self.0.set_duration_seconds(section, name, value);
    }
    fn set_milliseconds(&self, section: &str, name: &str, value: i64) {
        self.0.set_duration_ms(section, name, value);
    }
    fn move_option(&self, from: (&str, &str), to: (&str, &str)) {
        self.0.move_option(from, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toggle_is_read_and_shown_as_in_netdata_conf() {
        let config = Arc::new(Config::new());
        let options = IniOptions(config.clone());
        for (default, shown) in [
            (Toggle::No, "no"),
            (Toggle::Yes, "yes"),
            (Toggle::Auto, "auto"),
        ] {
            assert_eq!(options.toggle("plugin:test", shown, default), default);
            assert_eq!(config.get("plugin:test", shown, "?"), shown);
        }
        config.set("plugin:test", "set", "on demand");
        let read = options.toggle("plugin:test", "set", Toggle::No);
        assert_eq!(read, Toggle::Auto);
    }
}

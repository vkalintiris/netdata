// SPDX-License-Identifier: GPL-3.0-or-later
//! `[sqlite]`. C shows these options only when the file has them.

use nd_config::Config;

pub fn load(config: &Config) -> nd_sqlite::Settings {
    const SECTION: &str = "sqlite";
    let usual = nd_sqlite::Settings::default();
    let text = |name: &str, default: String| config.lookup(SECTION, name).unwrap_or(default);
    let number = |name: &str, default: i64| {
        if config.exists(SECTION, name) {
            config.get_number(SECTION, name, default)
        } else {
            default
        }
    };
    nd_sqlite::Settings {
        auto_vacuum: text("auto vacuum", usual.auto_vacuum),
        synchronous: text("synchronous", usual.synchronous),
        journal_mode: text("journal mode", usual.journal_mode),
        temp_store: text("temp store", usual.temp_store),
        journal_size_limit: number("journal size limit", usual.journal_size_limit),
        cache_size: number("cache size", usual.cache_size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_show_only_when_the_file_has_them() {
        let config = Config::new();
        assert_eq!(load(&config), nd_sqlite::Settings::default());
        assert!(!config.exists("sqlite", "cache size"));
        config.set("sqlite", "cache size", "-500");
        assert_eq!(load(&config).cache_size, -500);
    }
}

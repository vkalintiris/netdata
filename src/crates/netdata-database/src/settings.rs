// SPDX-License-Identifier: GPL-3.0-or-later
//! The section `[sqlite]` of `netdata.conf`, which C reads.
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub(crate) auto_vacuum: String,
    pub(crate) synchronous: String,
    pub(crate) journal_mode: String,
    pub(crate) temp_store: String,
    pub(crate) journal_size_limit: i64,
    pub(crate) cache_size: i64,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

/// Only the first call counts.
pub(crate) fn set(settings: Settings) {
    SETTINGS.get_or_init(|| settings);
}

pub(crate) fn get() -> &'static Settings {
    SETTINGS.get().expect("the settings are known")
}

/// Those of an Agent without a `netdata.conf`.
#[cfg(test)]
pub(crate) fn set_usual() {
    set(Settings {
        auto_vacuum: "INCREMENTAL".into(),
        synchronous: "NORMAL".into(),
        journal_mode: "WAL".into(),
        temp_store: "MEMORY".into(),
        journal_size_limit: 16 << 20,
        cache_size: -2000,
    });
}

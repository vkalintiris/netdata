// SPDX-License-Identifier: GPL-3.0-or-later

/// The `[sqlite]` section of `netdata.conf`. The defaults are what the C daemon uses when a key is absent.
///
/// The text values go into the `PRAGMA` statements unchecked, as in C: they come from the administrator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `auto vacuum`
    pub auto_vacuum: String,
    /// `synchronous`
    pub synchronous: String,
    /// `journal mode`
    pub journal_mode: String,
    /// `temp store`
    pub temp_store: String,
    /// `journal size limit`, in bytes. Ten times this is also the most the WAL of the metadata database may
    /// grow before cleanup holds back.
    pub journal_size_limit: i64,
    /// `cache size`: pages, or KiB when negative.
    pub cache_size: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_vacuum: "INCREMENTAL".into(),
            synchronous: "NORMAL".into(),
            journal_mode: "WAL".into(),
            temp_store: "MEMORY".into(),
            journal_size_limit: 16_777_216,
            cache_size: -2000,
        }
    }
}

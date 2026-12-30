// SPDX-License-Identifier: GPL-3.0-or-later
//! Which metrics have stored samples or may get some: `src/database/retention-rust.c`. Every build of the Agent has it.

unsafe extern "C" {
    /// Says of each of `count` metrics whether nobody needs it: the storage engine has no samples of it, in any tier, and no
    /// dimension in memory waits for its first one. When it cannot tell, all are false: the Agent runs or is built without DBengine,
    /// or a tier could not be opened.
    ///
    /// `uuids` and `are_empty` have `count` places, and all of `are_empty` are written. The caller MAY be the one that writes
    /// `netdata-meta.db`. It MUST NOT hold a lock of the storage engine: those of its index of metrics are taken inside. The
    /// answer is of one moment, a sample can come right after it.
    pub fn nd_agent_metrics_are_empty(uuids: *const [u8; 16], count: usize, are_empty: *mut bool);
}

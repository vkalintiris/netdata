// SPDX-License-Identifier: GPL-3.0-or-later
//! The sections of netdata.conf that are needed before the logger of the daemon runs, as typed values: who it runs as,
//! where its files are, and how it logs. The daemon reads the other sections in `netdatad/src/settings`.
//!
//! [`crate::NetdataConf::load`] reads `[directories]` and the first options of `[global]`; [`logs::load`] and
//! [`global::host`] come next.

pub mod directories;
pub mod global;
pub mod logs;

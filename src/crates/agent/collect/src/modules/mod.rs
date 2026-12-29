// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors.

mod file_nr;
mod loadavg;
mod net_dev;
mod wireless;

use crate::ModuleDef;

/// All of them, in the order in which they run.
pub const ALL: &[ModuleDef] = &[
    net_dev::MODULE,
    loadavg::MODULE,
    file_nr::MODULE,
    wireless::MODULE,
];

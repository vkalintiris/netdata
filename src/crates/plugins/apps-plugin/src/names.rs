// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of users and of their groups, which targets keep from their start.

use std::path::Path;

use user_names::{KeptNames, Names};

pub struct TargetNames {
    pub users: KeptNames,
    pub user_groups: KeptNames,
}

impl TargetNames {
    pub fn new(host_prefix: &Path) -> Self {
        Self {
            users: Names::of_users(host_prefix).into(),
            user_groups: Names::of_groups(host_prefix).into(),
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of users and of their groups, which targets keep from their start.

use std::path::Path;

use user_names::{KeptNames, Names};

use crate::own::group_names;

pub struct TargetNames {
    pub users: KeptNames,
    /// None where there are none.
    pub user_groups: Option<KeptNames>,
}

impl TargetNames {
    pub fn new(host_prefix: &Path) -> Self {
        Self {
            users: Names::of_users(host_prefix).into(),
            user_groups: group_names(host_prefix),
        }
    }
}

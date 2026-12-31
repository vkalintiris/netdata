// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes of a cgroup.

use std::path::PathBuf;

use crate::{
    modules::linux::cgroups::{Hierarchy, directory},
    read_once,
};

/// Those of `cgroup.procs`. Of the hierarchies of version 1 the one that lists most.
pub(super) fn processes(hierarchy: &Hierarchy, id: &str) -> Vec<u32> {
    let cpuacct: Option<PathBuf> = match hierarchy {
        Hierarchy::Unified(_) => None,
        Hierarchy::Legacy { cpuacct, .. } => cpuacct
            .as_ref()
            .map(|base| directory(base, id).join("cgroup.procs")),
    };
    let mut most = String::new();
    let mut lines = 0;
    for path in hierarchy.procs_files(id).chain(cpuacct) {
        let Ok(text) = read_once(&path) else {
            continue;
        };
        let count = text.lines().count();
        if count > lines {
            (most, lines) = (text, count);
        }
    }
    most.lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .filter(|pid| *pid > 0)
        .collect()
}

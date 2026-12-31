// SPDX-License-Identifier: GPL-3.0-or-later
//! Which target each process is counted in.
//!
//! For applications, in this order:
//!
//! 1. The group of `apps_groups.conf` whose words name the process.
//! 2. The target of its parent, since a program often starts helpers. Not so when the parent only starts others: the first
//!    process of the system, or a manager.
//! 3. A target with its own name. All threads of the kernel are in one target `kernel`.
//!
//! A process keeps its target until it, or an ancestor that it may have it from, becomes another program. So the children
//! of a program that ends stay with it.

use app_groups::AppGroups;
use user_names::KeptNames;

use crate::{
    files::OpenFiles,
    names::TargetNames,
    process::Process,
    table::Table,
    targets::{Family, Limits, Target, TargetId, Targets},
    usage::sum_up,
};

/// The process that all others come from.
const FIRST: u32 = 1;
const KERNEL: &str = "kernel";

/// The families of targets.
pub struct Families {
    pub apps: Family<String>,
    pub users: Family<u32>,
    pub user_groups: Family<u32>,
    /// The targets of the groups of the configuration, in their order.
    configured: Vec<TargetId>,
    /// For each process of the table: whether its application was found anew.
    moved: Vec<bool>,
}

impl Families {
    /// `users` and `user_groups` tell whether these have charts. The Function shows their names in any case.
    pub fn new(app_groups: &AppGroups, limits: Limits, users: bool, user_groups: bool) -> Self {
        let mut apps = Family::new("app", limits);
        let mut add = |name: &str| apps.add_permanent(name.into(), name);
        let configured = app_groups.names.iter().map(|name| add(name)).collect();
        let mut all = Self {
            apps,
            users: Family::new("user", limits),
            user_groups: Family::new("usergroup", limits),
            configured,
            moved: Vec::new(),
        };
        all.users.targets.with_charts = users;
        all.user_groups.targets.with_charts = user_groups;
        all
    }

    /// Finds the targets of all processes, and sums up what each uses.
    pub fn update(
        &mut self,
        table: &mut Table,
        files: &mut Option<OpenFiles>,
        app_groups: &AppGroups,
        names: &mut TargetNames,
        now: u64,
    ) {
        self.assign_apps(table, app_groups, now);
        sum_up(&mut self.apps.targets, table, files.as_mut(), |p| {
            p.member.app
        });
        assign_ids(&mut self.users, &mut names.users, table, now, |process| {
            (process.user, &mut process.member.user)
        });
        let targets = &mut self.users.targets;
        sum_up(targets, table, files.as_mut(), |p| p.member.user);

        let family = &mut self.user_groups;
        assign_ids(family, &mut names.user_groups, table, now, |process| {
            (process.user_group, &mut process.member.user_group)
        });
        let targets = &mut family.targets;
        sum_up(targets, table, files.as_mut(), |p| p.member.user_group);
    }

    pub fn each(&mut self) -> impl Iterator<Item = &mut Targets> {
        [
            &mut self.apps.targets,
            &mut self.users.targets,
            &mut self.user_groups.targets,
        ]
        .into_iter()
    }

    /// Ends the targets that nobody used for long, and gives them back.
    pub fn retire(&mut self, now: u64) -> Vec<Target> {
        let mut retired = self.apps.retire(now);
        for family in [&mut self.users, &mut self.user_groups] {
            retired.extend(family.retire(now));
        }
        retired
    }

    fn assign_apps(&mut self, table: &mut Table, app_groups: &AppGroups, now: u64) {
        self.moved.clear();
        for place in 0..table.len() {
            let Some(process) = table.at(place) else {
                break;
            };
            let parent = process.parent;
            let parent_moved = parent.is_some_and(|parent| self.moved.get(parent) == Some(&true));
            let member = process.member;
            // Its target is looked for when it is new or has another name, when it waits in `other` and there is room now, and
            // when its parent, whose target it may have, got one in this pass. All others keep theirs: also when the parent
            // ends and the process gets another one, which says nothing about what it is.
            let moved = process.renamed
                || member
                    .app
                    .is_none_or(|id| self.apps.targets.has_room_for(id))
                || (parent_moved && !member.configured);
            self.moved.push(moved);
            if !moved {
                continue;
            }

            let group = app_groups
                .of(&process.identity)
                .filter(|_| !process.manager);
            let configured = group.and_then(|group| self.configured.get(group).copied());
            let app = configured
                .or_else(|| inherited(table, process))
                .unwrap_or_else(|| {
                    let name = own_name(table, process).to_string();
                    self.apps.find(name, now, |name| name.as_str().into())
                });
            if let Some(process) = table.at_mut(place) {
                process.member.app = Some(app);
                process.member.configured = configured.is_some();
            }
        }
    }
}

/// Finds the targets of users, or of their groups. `parts` gives the number that a process has, and the place for its target.
fn assign_ids(
    family: &mut Family<u32>,
    names: &mut KeptNames,
    table: &mut Table,
    now: u64,
    parts: impl Fn(&mut Process) -> (u32, &mut Option<TargetId>),
) {
    for id in names.begin_round() {
        // its target has the number for a name
        family.forget(&id);
    }
    for process in table.iter_mut() {
        let (id, target) = parts(process);
        *target = Some(family.find(id, now, |id| names.name(*id)));
    }
}

/// The parent of a process, as far as it says what the process belongs to. The first process and managers start what has
/// nothing to do with them, so the way up ends below these, and what is there gives its name.
fn guardian<'a>(table: &'a Table, process: &Process) -> Option<&'a Process> {
    table
        .parent_of(process)
        .filter(|parent| parent.id != FIRST && !parent.manager)
}

/// The target of the parent. Unlike in [`guardian`] this can be the first process too, when `apps_groups.conf` names it: in
/// a container it is often the application itself, and then what it starts belongs to it. A manager has no part in the target
/// of its parent; [`own_name`] looks further up for it.
fn inherited(table: &Table, process: &Process) -> Option<TargetId> {
    if process.manager {
        return None;
    }
    let parent = table.parent_of(process).filter(|parent| !parent.manager)?;
    (parent.id != FIRST || parent.member.configured)
        .then_some(parent.member.app)
        .flatten()
}

/// A manager that was started by a program has the name of that one: a container runtime starts them.
fn own_name<'a>(table: &'a Table, process: &'a Process) -> &'a str {
    let mut top = process;
    while let Some(parent) = guardian(table, top) {
        top = parent;
    }
    if top.kernel { KERNEL } else { top.name() }
}

#[cfg(test)]
#[path = "assign_tests.rs"]
mod tests;

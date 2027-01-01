// SPDX-License-Identifier: GPL-3.0-or-later
//! Which target each process is counted in.
//!
//! For applications, in this order:
//!
//! 1. The group of `apps_groups.conf` whose words name the process.
//! 2. The target of its parent, since a program often starts helpers. Not so when the parent only starts others: the first
//!    process of the system, or a manager.
//! 3. A target with the name of the group that its program is in by its place, which only macOS has, or with its own name.
//!    All threads of the kernel are in one target `kernel`.
//!
//! A process keeps its target until it, or an ancestor that it may have it from, becomes another program. So the children
//! of a program that ends stay with it.

use std::sync::Arc;

use app_groups::AppGroups;
use user_names::KeptNames;

use crate::{
    files::OpenFiles,
    names::TargetNames,
    options::Settings,
    process::Process,
    system::Known,
    table::Table,
    targets::{Family, Limits, Target, TargetId, Targets},
    usage::sum_up,
};

/// The process that all others come from.
const FIRST: u32 = 1;
const KERNEL: &str = "kernel";
/// What belongs to no service.
const NO_SERVICE: &str = "not-services";

/// The families of targets.
pub struct Families {
    pub apps: Family<String>,
    pub users: Family<u32>,
    /// Empty where there are none, like [`Self::services`].
    pub user_groups: Family<u32>,
    /// The services of Windows, each with the processes that it started.
    pub services: Family<Arc<str>>,
    no_service: Arc<str>,
    pub known: Known,
    /// The targets of the groups of the configuration, in their order.
    configured: Vec<TargetId>,
    /// For each process of the table: whether its application was found anew.
    moved: Vec<bool>,
}

impl Families {
    /// The settings tell which of them have charts. The Function shows the names of users and groups in any case.
    pub fn new(app_groups: &AppGroups, limits: Limits, known: Known, settings: &Settings) -> Self {
        let mut apps = Family::new("app", limits);
        let mut add = |name: &str| apps.add_permanent(name.into(), name);
        let configured = app_groups.names.iter().map(|name| add(name)).collect();
        let mut all = Self {
            apps,
            users: Family::new("user", limits),
            user_groups: Family::new("usergroup", limits),
            services: Family::new("service", limits),
            no_service: NO_SERVICE.into(),
            known,
            configured,
            moved: Vec::new(),
        };
        all.users.targets.with_charts = settings.users;
        all.user_groups.targets.with_charts = settings.user_groups;
        all.services.targets.with_charts = settings.services;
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

        if self.known.titles && self.services.targets.with_charts {
            self.assign_services(table, now);
            let targets = &mut self.services.targets;
            sum_up(targets, table, files.as_mut(), |p| p.member.service);
        }

        let Some(names) = &mut names.user_groups else {
            return;
        };
        let family = &mut self.user_groups;
        assign_ids(family, names, table, now, |process| {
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
            &mut self.services.targets,
        ]
        .into_iter()
    }

    /// Ends the targets that nobody used for long, and gives them back.
    pub fn retire(&mut self, now: u64) -> Vec<Target> {
        let mut retired = self.apps.retire(now);
        for family in [&mut self.users, &mut self.user_groups] {
            retired.extend(family.retire(now));
        }
        retired.extend(self.services.retire(now));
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
                    let name = own_name(table, process, app_groups).to_string();
                    self.apps.find(name, now, |name| name.as_str().into())
                });
            if let Some(process) = table.at_mut(place) {
                process.member.app = Some(app);
                process.member.configured = configured.is_some();
            }
        }
    }

    /// A process belongs to the service that runs in it, or else to that of its parent. What a manager starts has nothing to
    /// do with the manager's own service.
    fn assign_services(&mut self, table: &mut Table, now: u64) {
        for place in 0..table.len() {
            let Some(process) = table.at(place) else {
                break;
            };
            let id = if let Some(name) = process.service() {
                self.services.find(name.into(), now, Arc::clone)
            } else {
                let parent = table.parent_of(process);
                let inherited = parent.filter(|parent| !parent.manager && !process.manager);
                let inherited = inherited.and_then(|parent| parent.member.service);
                inherited.unwrap_or_else(|| {
                    let none = self.no_service.clone();
                    self.services.find(none, now, Arc::clone)
                })
            };
            if let Some(process) = table.at_mut(place) {
                process.member.service = Some(id);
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
fn own_name<'a>(table: &'a Table, process: &'a Process, app_groups: &AppGroups) -> &'a str {
    let mut top = process;
    while let Some(parent) = guardian(table, top) {
        top = parent;
    }
    if top.kernel {
        return KERNEL;
    }
    // an interpreter has the name of its script, which says more than the place of the interpreter
    let is_program = |_: &&str| !app_groups.interpreters.any(&top.identity);
    let group = top.group.as_deref().filter(is_program);
    group.unwrap_or_else(|| top.identity.title_or_name())
}

#[cfg(test)]
#[path = "assign_tests.rs"]
mod tests;

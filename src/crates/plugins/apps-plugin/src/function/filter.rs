// SPDX-License-Identifier: GPL-3.0-or-later
//! The words that a caller can give, and which processes he wants.

use crate::{assign::Families, process::Process, targets::TargetId};

pub const HELP: &str = "\
apps.plugin / processes

Function `processes` presents all the currently running processes of the system.

The following filters are supported:

   category:NAME
      Shows only processes that are assigned the category `NAME` in apps_groups.conf

   user:NAME
      Shows only processes that are running as user name `NAME`.

   group:NAME
      Shows only processes that are running as group name `NAME`.

   process:NAME
      Shows only processes that their Command is `NAME` or their parent's Command is `NAME`.

   pid:NUMBER
      Shows only processes that their PID is `NUMBER` or their parent's PID is `NUMBER`

   uid:NUMBER
      Shows only processes that their UID is `NUMBER`

   gid:NUMBER
      Shows only processes that their GID is `NUMBER`

Filters can be combined. Each filter can be given only one time.
";

pub enum Wanted<'a> {
    Help,
    /// Only what the Function is.
    Description,
    Processes(Filter<'a>),
}

#[derive(Default)]
pub struct Filter<'a> {
    category: Option<TargetId>,
    user: Option<TargetId>,
    user_group: Option<TargetId>,
    process: Option<&'a str>,
    pid: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
}

fn number(value: &str) -> Result<Option<u32>, String> {
    let number = value.parse().map_err(|_| "This filter needs a number.")?;
    Ok(Some(number))
}

impl<'a> Filter<'a> {
    /// Words that mean nothing here are left alone: dashboards add some of their own. Of a filter that is
    /// given twice the first one counts.
    pub fn read(words: &'a [String], families: &Families) -> Result<Wanted<'a>, String> {
        let mut filter = Self::default();
        let mut only_description = false;
        for word in words {
            match word.split_once(':') {
                None if word == "help" => return Ok(Wanted::Help),
                None if word == "info" => only_description = true,
                Some(("category", name)) if filter.category.is_none() => {
                    let found = families.apps.targets.named(name);
                    filter.category = Some(found.ok_or("No category with that name found.")?);
                }
                Some(("user", name)) if filter.user.is_none() => {
                    let found = families.users.targets.named(name);
                    filter.user = Some(found.ok_or("No user with that name found.")?);
                }
                Some(("group", name)) if filter.user_group.is_none() => {
                    let found = families.user_groups.targets.named(name);
                    filter.user_group = Some(found.ok_or("No group with that name found.")?);
                }
                Some(("process", name)) if filter.process.is_none() => filter.process = Some(name),
                Some(("pid", value)) if filter.pid.is_none() => filter.pid = number(value)?,
                Some(("uid", value)) if filter.uid.is_none() => filter.uid = number(value)?,
                Some(("gid", value)) if filter.gid.is_none() => filter.gid = number(value)?,
                _ => {}
            }
        }
        Ok(if only_description {
            Wanted::Description
        } else {
            Wanted::Processes(filter)
        })
    }

    pub fn takes(&self, process: &Process, parent: Option<&Process>) -> bool {
        let member = &process.member;
        let named = |name: &str| {
            process.name() == name || parent.is_some_and(|parent| parent.name() == name)
        };
        self.category.is_none_or(|id| member.app == Some(id))
            && self.user.is_none_or(|id| member.user == Some(id))
            && self
                .user_group
                .is_none_or(|id| member.user_group == Some(id))
            && self.process.is_none_or(named)
            && self
                .pid
                .is_none_or(|id| process.id == id || process.parent_id == id)
            && self.uid.is_none_or(|id| process.user == id)
            && self.gid.is_none_or(|id| process.user_group == id)
    }
}

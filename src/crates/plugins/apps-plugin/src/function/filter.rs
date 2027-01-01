// SPDX-License-Identifier: GPL-3.0-or-later
//! The words that a caller can give, and which processes he wants.

use std::fmt::Write as _;

use crate::{assign::Families, process::Process, system::Known, targets::TargetId};

const HELP: &str = "\
apps.plugin / processes

Function `processes` presents all the currently running processes of the system.

The following filters are supported:
";
const HELP_END: &str = "
Filters can be combined. Each filter can be given only one time.
";

/// A filter: its word, what follows that, and what it chooses.
struct Kind {
    word: &'static str,
    value: &'static str,
    help: &'static str,
    is_there: fn(&Known) -> bool,
}

const fn kind(word: &'static str, value: &'static str, help: &'static str) -> Kind {
    Kind {
        word,
        value,
        help,
        is_there: |_| true,
    }
}

impl Kind {
    /// About the groups of users, or the numbers of both.
    const fn of_user_groups(mut self) -> Self {
        self.is_there = |known| known.user_groups;
        self
    }
}

static KINDS: [Kind; 7] = [
    kind(
        "category",
        "NAME",
        "processes that are assigned the category `NAME` in apps_groups.conf",
    ),
    kind(
        "user",
        "NAME",
        "processes that are running as user name `NAME`.",
    ),
    kind(
        "group",
        "NAME",
        "processes that are running as group name `NAME`.",
    )
    .of_user_groups(),
    kind(
        "process",
        "NAME",
        "processes that their Command is `NAME` or their parent's Command is `NAME`.",
    ),
    kind(
        "pid",
        "NUMBER",
        "processes that their PID is `NUMBER` or their parent's PID is `NUMBER`",
    ),
    kind("uid", "NUMBER", "processes that their UID is `NUMBER`").of_user_groups(),
    kind("gid", "NUMBER", "processes that their GID is `NUMBER`").of_user_groups(),
];

fn kinds(known: &Known) -> impl Iterator<Item = &'static Kind> {
    KINDS.iter().filter(|kind| (kind.is_there)(known))
}

/// What the word `help` is answered with.
pub fn help(known: &Known) -> String {
    let mut text = HELP.to_string();
    for Kind {
        word, value, help, ..
    } in kinds(known)
    {
        let _ = write!(text, "\n   {word}:{value}\n      Shows only {help}\n");
    }
    text + HELP_END
}

/// All filters in a row.
pub fn list(known: &Known) -> String {
    let filters: Vec<_> = kinds(known)
        .map(|kind| format!("{}:{}", kind.word, kind.value))
        .collect();
    filters.join(", ")
}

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
            let pair = word.split_once(':').filter(|(word, _)| {
                // one that is not for this system means nothing
                let known = KINDS.iter().find(|kind| kind.word == *word);
                known.is_none_or(|kind| (kind.is_there)(&families.known))
            });
            match pair {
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

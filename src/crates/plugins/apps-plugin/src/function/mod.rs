// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `processes`: a table with all processes of the last scan, or those that the caller asks for.

use std::time::{SystemTime, UNIX_EPOCH};

use nd_plugin::{Answer, Call, HttpAccess};
use nd_text::{
    JsonOptions, JsonWriter,
    fields::{finalize_with_expiry, table_begin},
};

use crate::{
    accounting::Accounting,
    cgroups::describe::describe,
    process::Process,
    system::System,
    targets::{TargetId, Targets},
};

mod columns;
mod filter;
#[cfg(test)]
pub(crate) mod tests;

use columns::{Cell, Column, Has, Row};
use filter::{Filter, Wanted};

pub const NAME: &str = "processes";
pub const HELP: &str = "Provides detailed process information including CPU usage, memory consumption, I/O statistics, \
file descriptors, page faults, and parent-child relationships (PPID) for all processes including those in containers.";

/// The daemon ends a plugin whose answer has more than 100 MiB.
const ANSWER_MAX: usize = 90 << 20;
/// The most bytes of the arguments that a row shows, and what it shows when all of them would be too much for an answer.
const ARGUMENTS_MAX: usize = 4096;
const ARGUMENTS_SHORT: usize = 128;

/// Charts over the columns: key, name, columns.
const CHARTS: [(&str, &str, &[&str]); 15] = [
    (
        "CPU",
        "CPU Utilization",
        &[
            "UserCPU",
            "SysCPU",
            "GuestCPU",
            "CUserCPU",
            "CSysCPU",
            "CGuestCPU",
        ],
    ),
    (
        "CPUCtxSwitches",
        "CPU Context Switches",
        &["vCtxSwitch", "iCtxSwitch"],
    ),
    (
        "Memory",
        "Memory",
        &["Virtual", "Resident", "Shared", "Swap"],
    ),
    ("MemoryPercent", "Memory Percentage", &["Memory"]),
    ("Reads", "I/O Reads", &["LReads", "PReads"]),
    ("Writes", "I/O Writes", &["LWrites", "PWrites"]),
    ("LogicalIO", "Logical I/O", &["LReads", "LWrites"]),
    ("PhysicalIO", "Physical I/O", &["PReads", "PWrites"]),
    ("IOCalls", "I/O Calls", &["ROps", "WOps"]),
    ("MinFlt", "Minor Page Faults", &["MinFlt", "CMinFlt"]),
    ("MajFlt", "Major Page Faults", &["MajFlt", "CMajFlt"]),
    ("Threads", "Threads", &["Threads"]),
    ("Processes", "Processes", &["Processes"]),
    ("FDs", "File Descriptors", &columns::FILES),
    ("Handles", "Handles", &["Handles"]),
];

const GROUP_BY: [(&str, &str, &[&str]); 5] = [
    ("PID", "Process Tree by PID", &["PPID"]),
    (
        "Category",
        "Process Tree by Category",
        &["Category", "PPID"],
    ),
    ("PPID", "Process Tree by Parent PID", &["PPID", "PID"]),
    ("User", "Process Tree by User", &["User", "PPID"]),
    ("Group", "Process Tree by Group", &["Group", "PPID"]),
];

pub fn answer<S: System>(call: &Call, accounting: &mut Accounting<S>) -> Answer {
    answer_within(call, accounting, ANSWER_MAX)
}

/// `most` is the most bytes of the table.
fn answer_within<S: System>(call: &Call, accounting: &mut Accounting<S>, most: usize) -> Answer {
    let filter = match Filter::read(&call.arguments, &accounting.families) {
        Ok(Wanted::Help) => {
            return Answer {
                format: "text/plain",
                ..Answer::json(filter::help(&S::KNOWN), 3600)
            };
        }
        Ok(Wanted::Description) => None,
        Ok(Wanted::Processes(filter)) => Some(filter),
        Err(reason) => return Answer::error(400, &reason),
    };

    let every = accounting.update_every;
    let mut json = begin(every);
    if let Some(filter) = filter {
        // arguments can have passwords
        let trusted = HttpAccess::SIGNED_ID
            | HttpAccess::SAME_SPACE
            | HttpAccess::SENSITIVE_DATA
            | HttpAccess::VIEW_AGENT_CONFIG;
        let arguments = accounting.settings.show_arguments || call.access.contains(trusted);
        let written = [ARGUMENTS_MAX, ARGUMENTS_SHORT].into_iter().any(|length| {
            json = begin(every);
            write_table(
                &mut json,
                accounting,
                &filter,
                arguments.then_some(length),
                most,
            )
        });
        if !written {
            return Answer::error(
                413,
                &format!(
                    "The table of these processes is too large. Ask for a part of them, with one of these: {}.",
                    filter::list(&S::KNOWN)
                ),
            );
        }
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let expires = now.map_or(0, |now| now.as_secs() as i64) + i64::from(every);
    Answer::json(finalize_with_expiry(json, expires), every.into())
}

fn begin(every: u32) -> JsonWriter {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    table_begin(&mut json, None, every.into(), HELP);
    json
}

/// Shows so many bytes of the arguments of each process, or none. False when it stopped since there are more than `most`
/// bytes.
fn write_table<S: System>(
    json: &mut JsonWriter,
    accounting: &mut Accounting<S>,
    filter: &Filter<'_>,
    arguments: Option<usize>,
    most: usize,
) -> bool {
    let total_memory = accounting.total_memory();
    let columns = columns::shown(&Has {
        known: S::KNOWN,
        arguments: arguments.is_some(),
        total_memory: total_memory > 0,
        proportion: accounting.has_proportional_memory(),
    });

    json.member_add_array("data");
    let mut largest = vec![0.0_f64; columns.len()];
    for process in accounting.scanner.table.iter() {
        if !filter.takes(process, accounting.scanner.table.parent_of(process)) {
            continue;
        }
        json.add_array_item_array();
        let row = Row {
            arguments_most: arguments.unwrap_or(0),
            ..row(accounting, process, total_memory)
        };
        for (column, largest) in columns.iter().zip(&mut largest) {
            write_cell(json, (column.value)(&row), largest);
        }
        json.array_close();
        if json.as_bytes().len() > most {
            return false;
        }
    }
    json.array_close();

    json.member_add_object("columns");
    for (index, (column, largest)) in columns.iter().zip(largest).enumerate() {
        column.describe(json, index, largest);
    }
    json.object_close();
    json.member_add_string("default_sort_column", "CPU");
    write_charts(json, &columns);
    true
}

fn row<'a, S: System>(
    accounting: &'a Accounting<S>,
    process: &'a Process,
    total_memory: u64,
) -> Row<'a> {
    let name = |targets: &'a Targets, id: Option<TargetId>| {
        let target = id.and_then(|id| targets.get(id));
        target.map_or("-", |target| &*target.name)
    };
    let (families, member) = (&accounting.families, process.member);
    let scans = accounting
        .scanner
        .number
        .saturating_sub(process.proportion.scan);
    Row {
        process,
        app: name(&families.apps.targets, member.app),
        user: name(&families.users.targets, member.user),
        user_group: name(&families.user_groups.targets, member.user_group),
        cgroup: describe(
            &accounting.scanner.cgroups,
            process.cgroup.as_deref(),
            process.name(),
        ),
        proportion_age: (process.proportion.scan > 0)
            .then(|| scans * u64::from(accounting.update_every)),
        total_memory,
        arguments_most: 0,
    }
}

fn write_cell(json: &mut JsonWriter, cell: Cell<'_>, largest: &mut f64) {
    match cell {
        Cell::Text(text) => json.add_array_item_string(&*text),
        Cell::Null => json.add_array_item_null(),
        Cell::Count(count) => {
            *largest = largest.max(count as f64);
            json.add_array_item_uint64(count);
        }
        Cell::Number(number) => {
            *largest = largest.max(number);
            json.add_array_item_double(number);
        }
    }
}

fn write_strings(json: &mut JsonWriter, key: &str, texts: &[&str]) {
    json.member_add_array(key);
    for text in texts {
        json.add_array_item_string(text);
    }
    json.array_close();
}

fn write_charts(json: &mut JsonWriter, columns: &[&Column]) {
    let has = |key: &str| columns.iter().any(|column| column.key == key);
    json.member_add_object("charts");
    for (key, name, of) in CHARTS {
        let of: Vec<&str> = of.iter().copied().filter(|column| has(column)).collect();
        if of.is_empty() {
            continue;
        }
        json.member_add_object(key);
        json.member_add_string("name", name);
        json.member_add_string("type", "stacked-bar");
        write_strings(json, "columns", &of);
        json.object_close();
    }
    json.object_close();

    json.member_add_array("default_charts");
    for chart in ["CPU", "Memory"] {
        json.add_array_item_array();
        json.add_array_item_string(chart);
        json.add_array_item_string("Category");
        json.array_close();
    }
    json.array_close();

    json.member_add_object("group_by");
    for (key, name, of) in GROUP_BY {
        if !of.iter().all(|column| has(column)) {
            continue;
        }
        json.member_add_object(key);
        json.member_add_string("name", name);
        write_strings(json, "columns", of);
        json.object_close();
    }
    json.object_close();
}

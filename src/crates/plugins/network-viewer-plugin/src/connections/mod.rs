// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `network-connections`: a table of the sockets.
//!
//! With `sockets:detailed` each socket has a row. With `sockets:aggregated` those that a person would not tell apart are
//! one row with their number: same process, same service, same state. Both are made of [`Group`]s, a socket alone being the
//! smallest one. `columns` says what is shown of them.

mod columns;
mod group;
mod row;

use local_sockets::Socket;
use nd_plugin::{Answer, function_table::charts};
use nd_text::JsonWriter;

use crate::{
    functions::{Sources, now, placements},
    limits::{Limits, Stop},
    system, table,
};
use group::Group;

pub const NAME: &str = "network-connections";
pub const HELP: &str = "Shows active network connections with protocol details, states, addresses, ports, and performance metrics.";

const TOO_LARGE: &str = "There are too many sockets for a table of them. Ask for the aggregated view (sockets:aggregated), \
    or for topology:network-connections with fewer directions and protocols.";

/// Seconds until the table is asked for again.
const EVERY: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Detailed,
    Aggregated,
}

/// Answers with the table, or with its description only when `info` is among the words. The last word counts.
pub fn answer(sources: &Sources, words: &[String], limits: &Limits<'_>) -> Answer {
    let mut view = View::Detailed;
    for word in words {
        match word.as_str() {
            "sockets:aggregated" => view = View::Aggregated,
            "sockets:detailed" => view = View::Detailed,
            "info" => return finish(Ok(begin())),
            _ => {}
        }
    }
    let snapshot = match sources.scan(&local_sockets::Query::everything()) {
        Ok(snapshot) => snapshot,
        Err(error) => return Answer::error(500, &format!("cannot read the sockets: {error}")),
    };
    // reading them may have taken long
    if let Err(stop) = limits.check() {
        return finish(Err(stop));
    }
    let cgroups = sources.cgroups(&snapshot.sockets);
    let mut placements = placements(&snapshot.sockets, &cgroups, &sources.users);
    sources.own.name_groups(&mut placements);
    let context = row::Context {
        own_namespace: snapshot.own_namespace,
        users: &sources.users,
        services: &sources.services,
        placements: &placements,
        rates: &sources.socket_rates(),
    };
    finish(table(view, &context, &snapshot.sockets, limits))
}

fn finish(json: Result<JsonWriter, Stop>) -> Answer {
    let mut json = match json {
        Ok(json) => json,
        Err(stop) => return stop.answer(TOO_LARGE),
    };
    json.member_add_uint64("expires", now() + u64::from(EVERY));
    Answer::json(json.finalize(), EVERY.into())
}

fn begin() -> JsonWriter {
    let mut json = table::begin(EVERY, HELP);
    // options come as words after the name, not in a payload
    json.member_add_uint64("v", 1);
    table::strings(&mut json, "accepted_params", &["sockets"]);
    json.member_add_array("required_params");
    json.add_array_item_object();
    json.member_add_string("id", "sockets");
    json.member_add_string("name", "Sockets");
    json.member_add_string("help", "Select the source type to query");
    json.member_add_boolean("unique_view", true);
    json.member_add_string("type", "select");
    json.member_add_array("options");
    for (id, name) in [
        ("aggregated", "Aggregated view of sockets"),
        ("detailed", "Detailed view of all sockets"),
    ] {
        json.add_array_item_object();
        json.member_add_string("id", id);
        json.member_add_string("name", name);
        json.object_close();
    }
    json.array_close();
    json.object_close();
    json.array_close();
    json
}

fn table(
    view: View,
    context: &row::Context<'_>,
    sockets: &[Socket],
    limits: &Limits<'_>,
) -> Result<JsonWriter, Stop> {
    let groups = match view {
        View::Detailed => sockets.iter().map(Group::of).collect(),
        View::Aggregated => group::aggregate(sockets, limits)?,
    };
    let mut json = begin();
    if view == View::Aggregated {
        json.member_add_object("aggregated_view");
        json.member_add_string("column", "Count");
        json.member_add_string("results_label", "unique combinations");
        json.member_add_string("aggregated_label", "sockets");
        json.object_close();
    }
    let rows = groups.iter().map(|group| context.row(group));
    table::rows(&mut json, columns::of(view), rows, limits)?;
    json.member_add_string(
        "default_sort_column",
        match view {
            View::Aggregated => "Count",
            View::Detailed => "Direction",
        },
    );
    // the dashboard has a drawing of its own for this table
    json.member_add_object("custom_charts");
    json.member_add_object("Network Map");
    json.member_add_string("type", "network-viewer");
    json.object_close();
    json.object_close();
    charts(
        &mut json,
        &[
            ("Count by Direction", &["Direction"]),
            ("Count by Process", &["Process"]),
            ("Count by Protocol", &["Protocol"]),
        ],
        &[("Count", "Direction"), ("Count", "Process")],
    );
    let groups = [
        ("Direction", "Direction"),
        ("Protocol", "Protocol"),
        ("Namespace", "Namespace"),
        ("Process", "Process"),
        ("LocalIP", "Local IP"),
        ("LocalPort", "Local Port"),
        ("RemoteIP", "Remote IP"),
        ("RemotePort", "Remote Port"),
    ];
    let count = match view {
        View::Aggregated => 4,
        View::Detailed => groups.len(),
    };
    table::group_by(
        &mut json,
        &[groups.split_at(count).0, system::MORE_GROUPS].concat(),
    );
    Ok(json)
}

#[cfg(test)]
mod tests;

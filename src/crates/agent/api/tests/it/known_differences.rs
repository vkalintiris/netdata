// SPDX-License-Identifier: GPL-3.0-or-later
//! Where our answers are meant to differ from those of the C daemon, all of them for this crate: descriptions, data,
//! badges and weights. (What changes from run to run is masked beside each comparison.)

use serde_json::Value;

/// Members of a description that are of the machine, of the moment, or of a subsystem that the test does not have.
pub const NOT_COMPARED: &[&str] = &[
    "application",
    "cloud",
    "db_size",
    "timings",
    "buildinfo",
    "hw",
    "os",
    "functions",
    "streaming_path",
    "source",
    "uuid",
    "v",
    "version",
    "since",
    "age",
    "duration",
    "history",
    "searches",
    "contexts_hard_hash",
    // an estimate of each daemon's own structures
    "rrd_memory_bytes",
    // C publishes versions for Cloud only when claimed
    "contexts_soft_hash",
    // the state of C's queues, which the catalogue does not have
    "queued_reasons",
    "last_queued",
    "scheduled_dispatch",
    "last_dequeued",
    "dispatches",
    "hub_version",
    "pp_reasons",
    "pp_last_queued",
    "pp_last_dequeued",
    "pp_executed",
];

/// Differences of a description that are meant, or that come from below this crate.
pub fn description(url: &str, path: &str, c: &Value, ours: &Value) -> bool {
    let only_one_has_it = c.is_null() != ours.is_null();
    // the catalogue of contexts merges the texts of `disk.io` (`sda`, `sdb`) at other moments than C, and `q` then finds
    // the searched word in them too
    path.ends_with("/family") && (path.starts_with("/contexts/disk.io") || path == "/family")
        || path.ends_with("/title") && (path.starts_with("/contexts/disk.io") || path == "/title")
        || url == "/api/v3/q?q=sda" && path == "/contexts/disk.io/matched"
        // C filters by the last time it wrote down for a context, which is old for one that is collected
        || url == "/api/v1/contexts?after=-100&before=-1&options=charts"
        // C forgets that a chart was hidden once only the database has it
        || url.starts_with("/host/arch/") && path == "/contexts/app.secret" && only_one_has_it
}

/// Which values of a kind of request differ.
pub enum Values {
    All,
    /// C says zero.
    ZeroInC,
    /// C says `null`.
    NullInC,
    /// Numbers within 5 % of each other.
    Near,
    /// Those whose path ends with this.
    EndingWith(&'static str),
}

/// For data, badges and weights: a part of the request, the start of the path of a value, and which of those values.
const DATA: &[(&str, &str, Values)] = &[
    // the model keeps labels by name, C in the order they came
    (
        "options=all-dimensions,jsonwrap",
        "/full_chart_labels/",
        Values::All,
    ),
    // C loses the wildcard of a label value when patterns name two labels, and finds nothing
    ("labels=dev:sd*,k:one", "/", Values::All),
    // one dimension without data makes every share of C zero
    (
        "scope_contexts=fx.*",
        "/db/dimensions/sts/con/",
        Values::All,
    ),
    // C writes null for the share of the rest
    (
        "cardinality-limit-all",
        "/summary/dimensions/2/con",
        Values::NullInC,
    ),
    // C does not count the points of a tier when one query serves a whole context
    ("/weights?", "/db/db_points_per_tier/", Values::ZeroInC),
    // and that one query reads a slower chart at the rate of the fastest, which moves its figures
    (
        "/api/v2/weights?contexts=",
        "/db/db_points_read",
        Values::All,
    ),
    (
        "/api/v3/weights?contexts=",
        "/db/db_points_read",
        Values::All,
    ),
    (
        "/api/v2/weights?contexts=",
        "/db/query_result_points",
        Values::All,
    ),
    (
        "/api/v3/weights?contexts=",
        "/db/query_result_points",
        Values::All,
    ),
    (
        "/api/v3/weights?scope_contexts=",
        "/db/db_points_read",
        Values::All,
    ),
    ("/weights?", "/result/", Values::Near),
    // A metric that C asks alone is all of its percentage. C computes `v * 100 / v`, which is not always 100, and
    // ranks by the rounding; here all of them are equal.
    (
        "/v1/weights?after=1798572572&before=1798572652&points=80&method=anomaly-rate&options=percentage",
        "/contexts/fx.ctx/",
        Values::All,
    ),
    (
        "/v1/weights?after=1798572572&before=1798572652&points=80&options=percentage",
        "/contexts/fx.ctx/",
        Values::All,
    ),
    (
        "/v3/weights?after=1798572572&before=1798572652&points=80&method=anomaly-rate&options=percentage",
        "/result/",
        Values::EndingWith("/5"),
    ),
];

/// Whether a value of an answer with data is meant to differ.
pub fn data(request: &str, path: &str, c: &Value, ours: &Value) -> bool {
    let (Some(number_of_c), number) = (c.as_f64(), ours.as_f64()) else {
        return data_rules(request, path).any(|values| match values {
            Values::All => !c.is_null() && !ours.is_null(),
            // a list or an object at that place is looked into, not passed over
            Values::EndingWith(end) => path.ends_with(end) && !c.is_array() && !c.is_object(),
            Values::NullInC => c.is_null() && !ours.is_null(),
            Values::ZeroInC | Values::Near => false,
        });
    };
    data_rules(request, path).any(|values| match values {
        Values::All => !ours.is_null(),
        Values::ZeroInC => number_of_c == 0.0,
        Values::Near => number.is_some_and(|ours| {
            (ours - number_of_c).abs() <= 0.05 * ours.abs().max(number_of_c.abs())
        }),
        Values::EndingWith(end) => path.ends_with(end),
        Values::NullInC => false,
    })
}

fn data_rules<'a>(request: &'a str, path: &'a str) -> impl Iterator<Item = &'static Values> + 'a {
    DATA.iter()
        .filter(move |(asked, start, _)| request.contains(asked) && path.starts_with(start))
        .map(|(_, _, values)| values)
}

/// Whether a line about the type or the text of an answer with data is meant. `body` is what C answered.
pub fn data_line(request: &str, line: &str, body: &Value) -> bool {
    // C calls a script JSON when it has the wrapper, and browsers refuse to run that
    line.starts_with("type: application/javascript")
        && (request.contains("format=jsonp") || body.as_str().is_some_and(|b| b.starts_with("h({")))
        || request.contains("minimal") && line.starts_with("text: ") && line.contains("_collect_")
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of v1, by chart and by context.

use nd_text::JsonWriter;
use nd_weights::{Aggregate, Weight};

use super::{Scored, result_limit, statistics, tiers, times};
use crate::data::{AnswerOptions as _, Options, options_member, writer};

fn header(scored: &Scored<'_>) -> JsonWriter {
    let weights = scored.weights;
    let options = weights.options;
    let rfc3339 = options.contains(Options::RFC3339);
    let mut json = writer(options);
    let highlight = weights.windows.highlight;
    times(
        &mut json,
        ["after", "before"],
        highlight.after,
        highlight.before,
        rfc3339,
    );
    json.member_add_time_t("duration", highlight.duration());
    json.member_add_uint64("points", weights.windows.points as u64);
    if let Some(baseline) = weights.windows.baseline {
        times(
            &mut json,
            ["baseline_after", "baseline_before"],
            baseline.span.after,
            baseline.span.before,
            rfc3339,
        );
        json.member_add_time_t("baseline_duration", baseline.span.duration());
        let points = weights.windows.points << baseline.shifts;
        json.member_add_uint64("baseline_points", points as u64);
    }
    json.member_add_object("statistics");
    json.member_add_double("query_time_ms", weights.duration.as_secs_f64() * 1000.0);
    statistics(&mut json, weights, tiers(scored.metrics));
    json.object_close();
    json.member_add_string("group", scored.request.query.grouping.name());
    json.member_add_string("method", weights.method.name());
    options_member(&mut json, options);
    json
}

/// The totals that close the answer. None when no dimension was written.
fn tail(mut json: JsonWriter, scored: &Scored<'_>, written: usize) -> Option<Vec<u8>> {
    let weights = scored.weights;
    json.member_add_uint64("correlated_dimensions", weights.results.len() as u64);
    json.member_add_uint64("total_dimensions_count", weights.examined as u64);
    result_limit(
        &mut json,
        weights.limit,
        weights.results.len(),
        written,
        "dimensions",
    );
    (written > 0).then(|| json.finalize())
}

pub(super) fn by_chart(scored: &Scored<'_>) -> Option<Vec<u8>> {
    let mut json = header(scored);
    let metric = |w: &Weight| scored.metrics.get(w.metric);
    let mut written = 0;
    json.member_add_object("correlated_charts");
    let shown: Vec<&Weight> = scored
        .weights
        .results
        .iter()
        .filter(|w| w.selected)
        .collect();
    let instance = |w: &&Weight| metric(w).map(|m| std::sync::Arc::as_ptr(&m.instance));
    for run in shown.chunk_by(|a, b| instance(a) == instance(b)) {
        let Some(first) = run.first().and_then(|w| metric(w)) else {
            continue;
        };
        json.member_add_object(&first.instance.id);
        json.member_add_string("context", &first.instance.context.id);
        json.member_add_object("dimensions");
        for weight in run {
            if let Some(m) = metric(weight) {
                json.member_add_double(&*m.name, weight.value);
                written += 1;
            }
        }
        json.object_close();
        json.object_close();
    }
    json.object_close();
    tail(json, scored, written)
}

/// The average of all the scores of a chart or context, shown or not.
fn average(run: &[&Weight]) -> f64 {
    let mut all = Aggregate::default();
    run.iter().for_each(|w| all.add(w));
    all.average()
}

pub(super) fn by_context(scored: &Scored<'_>) -> Option<Vec<u8>> {
    let mut json = header(scored);
    let metric = |w: &Weight| scored.metrics.get(w.metric);
    let mut written = 0;
    json.member_add_object("contexts");
    let all: Vec<&Weight> = scored.weights.results.iter().collect();
    let context = |w: &&Weight| metric(w).map(|m| m.instance.context.id.as_str());
    let instance = |w: &&Weight| metric(w).map(|m| m.instance.id.as_str());
    for of_context in all.chunk_by(|a, b| context(a) == context(b)) {
        let Some(first) = of_context.first() else {
            continue;
        };
        let (true, Some(m)) = (first.context_selected, metric(first)) else {
            continue;
        };
        json.member_add_object(&m.instance.context.id);
        json.member_add_object("charts");
        for of_instance in of_context.chunk_by(|a, b| instance(a) == instance(b)) {
            let Some(first) = of_instance.first() else {
                continue;
            };
            let (true, Some(m)) = (first.instance_selected, metric(first)) else {
                continue;
            };
            json.member_add_object(&m.instance.id);
            json.member_add_object("dimensions");
            for weight in of_instance.iter().filter(|w| w.selected) {
                if let Some(m) = metric(weight) {
                    json.member_add_double(&*m.name, weight.value);
                    written += 1;
                }
            }
            json.object_close();
            json.member_add_double("weight", average(of_instance));
            json.object_close();
        }
        json.object_close();
        json.member_add_double("weight", average(of_context));
        json.object_close();
    }
    json.object_close();
    tail(json, scored, written)
}

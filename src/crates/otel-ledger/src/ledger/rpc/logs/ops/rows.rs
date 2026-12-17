//! The answer of `rows` from the engine's page: the rows on the wire, the
//! shared tables of resources and scopes, the cut of long values and the
//! byte budget (design 2.3); and the answer of `record`, cut only when it
//! would pass its own budget.
//!
//! The page is counted as it is built, in page order: a row's bytes and the
//! bytes of the resource and scope it adds to the shared tables. The page
//! ends before the first row that would pass `max_bytes`; the first row is
//! always kept, its own values cut further until it fits.

use std::collections::HashMap;

use super::wire::{Cut, Issue, RecordAnswer, RowWire, ScopeWire};

/// Values longer than this many bytes are cut.
pub(crate) const CUT_BYTES: usize = 16 * 1024;

/// The rows of a page on the wire, and the tables they index.
#[derive(Debug, Default)]
pub(crate) struct Built {
    pub(crate) rows: Vec<RowWire>,
    pub(crate) resources: Vec<Vec<(String, String)>>,
    pub(crate) scopes: Vec<ScopeWire>,
    /// Set when the only row passes the page's bytes even with every value
    /// cut to nothing: it is then given without its pairs.
    pub(crate) too_large: Option<Issue>,
}

/// The prefix of `value` of at most `max` bytes, at a character boundary.
fn prefix(value: &str, max: usize) -> &str {
    if value.len() <= max {
        return value;
    }
    let mut end = max;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

/// `value` cut at `max` bytes; a cut is recorded in `cut` under `key`.
fn cut_value(key: &str, value: &str, max: usize, cut: &mut Vec<Cut>) -> String {
    let kept = prefix(value, max);
    if kept.len() < value.len() {
        cut.push((key.to_string(), value.len() as u64, 0));
    }
    kept.to_string()
}

/// `pairs` with their values cut at `max` bytes; a cut is recorded in `cut`
/// under its key after `at`, with its place among the values of that key.
fn cut_pairs(
    at: &str,
    pairs: &[(String, String)],
    max: usize,
    cut: &mut Vec<Cut>,
) -> Vec<(String, String)> {
    if pairs.iter().all(|(_, value)| value.len() <= max) {
        return pairs.to_vec();
    }
    let mut seen: HashMap<&str, u32> = HashMap::new();
    let mut out = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        let nth = seen.entry(key).or_insert(0);
        let kept = prefix(value, max);
        if kept.len() < value.len() {
            cut.push((format!("{at}{key}"), value.len() as u64, *nth));
        }
        *nth += 1;
        out.push((key.clone(), kept.to_string()));
    }
    out
}

/// A shared table entry and the cuts of its values, which every row that
/// references it lists.
struct Shared<T> {
    entry: T,
    cut: Vec<Cut>,
    /// Its JSON length.
    bytes: usize,
}

fn resource_entry(resource: &[(String, String)], max: usize) -> Shared<Vec<(String, String)>> {
    let mut cut = Vec::new();
    let entry = cut_pairs("resource.attributes.", resource, max, &mut cut);
    let bytes = json_len(&entry);
    Shared { entry, cut, bytes }
}

fn scope_entry(scope: &sfsq::logs::RowScope, max: usize) -> Shared<ScopeWire> {
    let mut cut = Vec::new();
    let name = scope
        .name
        .as_deref()
        .map(|v| cut_value("scope.name", v, max, &mut cut));
    let version = scope
        .version
        .as_deref()
        .map(|v| cut_value("scope.version", v, max, &mut cut));
    let attributes = cut_pairs("scope.attributes.", &scope.attributes, max, &mut cut);
    let entry = ScopeWire {
        name,
        version,
        attributes,
    };
    let bytes = json_len(&entry);
    Shared { entry, cut, bytes }
}

fn json_len<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_vec(value)
        .expect("serializing strings and numbers to work")
        .len()
}

fn level_word(level: Option<sfsq::logs::RowLevel>) -> Option<&'static str> {
    match level? {
        sfsq::logs::RowLevel::Level(level) => Some(level.name()),
        sfsq::logs::RowLevel::Unknown => Some("unknown"),
    }
}

/// The members of a row on the wire that are not its values, which `rows`
/// and `record` share; the values are left empty.
fn row_head(row: &sfsq::logs::LogRow, resource: usize, scope: usize) -> RowWire {
    RowWire {
        id: row.id.encode(),
        t: row.id.timestamp_ns.to_string(),
        t_source: match row.time_source {
            sfsq::logs::TimeSource::Record => "record",
            sfsq::logs::TimeSource::Observed => "observed",
        },
        resource,
        scope,
        severity_text: None,
        severity_number: None,
        level: level_word(row.level),
        trace_id: row.trace_id.map(|id| id.to_string()),
        span_id: row.span_id.map(|id| id.to_string()),
        flags: row.flags,
        observed: row.observed_ns.map(|ns| ns.to_string()),
        event_name: None,
        body: None,
        fields: Vec::new(),
        cut: Vec::new(),
    }
}

/// One row on the wire, its own values cut at `max` bytes, the cuts of its
/// resource and scope appended.
fn row_wire(
    row: &sfsq::logs::LogRow,
    resource: usize,
    scope: usize,
    shared_cut: &[Cut],
    max: usize,
) -> RowWire {
    let mut cut = Vec::new();
    let mut named = |key: &str, value: &Option<String>| {
        value.as_deref().map(|v| cut_value(key, v, max, &mut cut))
    };
    let severity_text = named("severity_text", &row.severity_text);
    let severity_number = named("severity_number", &row.severity_number);
    let event_name = named("event_name", &row.event_name);
    let body = named("body", &row.body);
    let fields = cut_pairs("", &row.fields, max, &mut cut);
    cut.extend(shared_cut.iter().cloned());

    RowWire {
        severity_text,
        severity_number,
        event_name,
        body,
        fields,
        cut,
        ..row_head(row, resource, scope)
    }
}

/// The answer of `record`: the record with its resource and scope beside
/// it (`resource` and `scope` are 0), whole when that fits `max_bytes` as
/// serialized. Past it every value is cut at the longest length that fits,
/// and marked as a row's cuts are; when even values cut to nothing do not
/// fit (the keys alone pass it), a `too_large` issue.
pub(crate) fn record_answer(row: &sfsq::logs::LogRow, max_bytes: usize) -> RecordAnswer {
    let whole = record_cut_at(row, usize::MAX);
    let whole_bytes = json_len(&whole);
    if whole_bytes <= max_bytes {
        return whole;
    }
    drop(whole);

    let mut fits = record_cut_at(row, 0);
    if json_len(&fits) > max_bytes {
        let detail = format!(
            "the record takes {whole_bytes} bytes as JSON, more than the {max_bytes} an answer \
             may take even with every value cut"
        );
        return RecordAnswer::NotAnswered {
            issues: vec![Issue::TooLarge {
                bytes: whole_bytes as u64,
                detail,
            }],
        };
    }
    // Cut at `lo` the answer fits; at `hi` it does not: there no value is
    // cut, or the longest keeps at least `max_bytes` of its bytes. The size
    // grows with the length cut at, except where a cut's mark outweighs the
    // bytes it saves, so the length found fits but may not be the longest
    // that does.
    let mut lo = 0;
    let mut hi = longest_value(row).min(max_bytes);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        let answer = record_cut_at(row, mid);
        if json_len(&answer) <= max_bytes {
            lo = mid;
            fits = answer;
        } else {
            hi = mid;
        }
    }
    fits
}

/// `record`'s answer with every value cut at `max` bytes.
fn record_cut_at(row: &sfsq::logs::LogRow, max: usize) -> RecordAnswer {
    let resource = resource_entry(&row.resource, max);
    let scope = scope_entry(&row.scope, max);
    let mut shared_cut = resource.cut;
    shared_cut.extend(scope.cut);
    RecordAnswer::Found {
        record: Box::new(row_wire(row, 0, 0, &shared_cut, max)),
        resource: resource.entry,
        scope: scope.entry,
    }
}

/// The length in bytes of the longest value of `row`, its resource and
/// scope.
fn longest_value(row: &sfsq::logs::LogRow) -> usize {
    let mut longest = 0;
    let named = [
        &row.severity_text,
        &row.severity_number,
        &row.event_name,
        &row.body,
        &row.scope.name,
        &row.scope.version,
    ];
    for value in named.into_iter().flatten() {
        longest = longest.max(value.len());
    }
    for pairs in [&row.fields, &row.resource, &row.scope.attributes] {
        for (_, value) in pairs {
            longest = longest.max(value.len());
        }
    }
    longest
}

/// A page of `row` alone, whose resource and scope pass `max_bytes` by
/// themselves: every value is cut as in `record`'s answer or, when the keys
/// pass it too, the row comes without its pairs and the page says so.
fn alone(row: &sfsq::logs::LogRow, max_bytes: usize) -> Built {
    let too_large = match record_answer(row, max_bytes) {
        RecordAnswer::Found {
            record,
            resource,
            scope,
        } => {
            return Built {
                rows: vec![*record],
                resources: vec![resource],
                scopes: vec![scope],
                too_large: None,
            };
        }
        RecordAnswer::NotAnswered { issues } => issues.into_iter().next(),
        // Only the handler says a record is gone.
        RecordAnswer::Gone { .. } => None,
    };
    Built {
        rows: vec![row_head(row, 0, 0)],
        resources: vec![Vec::new()],
        scopes: vec![ScopeWire {
            name: None,
            version: None,
            attributes: Vec::new(),
        }],
        too_large,
    }
}

/// The rows of `page` that fit `max_bytes`, with their tables. The caller
/// ends the page after the rows returned.
pub(crate) fn build(page: &[sfsq::logs::LogRow], max_bytes: usize) -> Built {
    let mut built = Built::default();
    let mut resource_cuts: Vec<Vec<Cut>> = Vec::new();
    let mut scope_cuts: Vec<Vec<Cut>> = Vec::new();
    let mut resource_of: HashMap<&[(String, String)], usize> = HashMap::new();
    let mut scope_of: HashMap<&sfsq::logs::RowScope, usize> = HashMap::new();
    let mut used = 0usize;

    for row in page {
        // A table entry this row adds, not yet in the tables.
        let mut added = 0;
        let new_resource = match resource_of.get(row.resource.as_slice()) {
            Some(&i) => (i, None),
            None => {
                let entry = resource_entry(&row.resource, CUT_BYTES);
                added += entry.bytes + 1;
                (built.resources.len(), Some(entry))
            }
        };
        let new_scope = match scope_of.get(&row.scope) {
            Some(&i) => (i, None),
            None => {
                let entry = scope_entry(&row.scope, CUT_BYTES);
                added += entry.bytes + 1;
                (built.scopes.len(), Some(entry))
            }
        };
        let resource_cut: &[Cut] = match &new_resource.1 {
            Some(entry) => &entry.cut,
            None => &resource_cuts[new_resource.0],
        };
        let scope_cut: &[Cut] = match &new_scope.1 {
            Some(entry) => &entry.cut,
            None => &scope_cuts[new_scope.0],
        };
        let mut shared_cut = resource_cut.to_vec();
        shared_cut.extend(scope_cut.iter().cloned());

        let mut wire = row_wire(row, new_resource.0, new_scope.0, &shared_cut, CUT_BYTES);
        let mut bytes = json_len(&wire) + 1 + added;
        if used + bytes > max_bytes {
            if !built.rows.is_empty() {
                break;
            }
            // The first row is always returned, so that every page moves the
            // walk on: cut its own values further until it fits.
            let mut max = CUT_BYTES;
            while used + bytes > max_bytes && max > 0 {
                max /= 4;
                wire = row_wire(row, new_resource.0, new_scope.0, &shared_cut, max);
                bytes = json_len(&wire) + 1 + added;
            }
            if bytes > max_bytes {
                return alone(row, max_bytes);
            }
        }
        used += bytes;
        built.rows.push(wire);
        if let (i, Some(entry)) = new_resource {
            resource_of.insert(row.resource.as_slice(), i);
            built.resources.push(entry.entry);
            resource_cuts.push(entry.cut);
        }
        if let (i, Some(entry)) = new_scope {
            scope_of.insert(&row.scope, i);
            built.scopes.push(entry.entry);
            scope_cuts.push(entry.cut);
        }
    }
    built
}

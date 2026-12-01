//! The answer of `rows` from the engine's page: the rows on the wire, the
//! shared tables of resources and scopes, the cut of long values and the
//! byte budget (design 2.3).
//!
//! The page is counted as it is built, in page order: a row's bytes and the
//! bytes of the resource and scope it adds to the shared tables. The page
//! ends before the first row that would pass `max_bytes`; the first row is
//! always kept, its own values cut further until it fits.

use std::collections::HashMap;

use super::wire::{RowWire, ScopeWire};

/// Values longer than this many bytes are cut.
pub(crate) const CUT_BYTES: usize = 16 * 1024;

/// The rows of a page on the wire, and the tables they index.
#[derive(Debug, Default)]
pub(crate) struct Built {
    pub(crate) rows: Vec<RowWire>,
    pub(crate) resources: Vec<Vec<(String, String)>>,
    pub(crate) scopes: Vec<ScopeWire>,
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
fn cut_value(key: &str, value: &str, max: usize, cut: &mut Vec<(String, u64)>) -> String {
    let kept = prefix(value, max);
    if kept.len() < value.len() {
        cut.push((key.to_string(), value.len() as u64));
    }
    kept.to_string()
}

/// A shared table entry and the cuts of its values, which every row that
/// references it lists.
struct Shared<T> {
    entry: T,
    cut: Vec<(String, u64)>,
    /// Its JSON length.
    bytes: usize,
}

fn resource_entry(resource: &[(String, String)]) -> Shared<Vec<(String, String)>> {
    let mut cut = Vec::new();
    let mut entry = Vec::with_capacity(resource.len());
    for (key, value) in resource {
        let path = format!("resource.attributes.{key}");
        entry.push((key.clone(), cut_value(&path, value, CUT_BYTES, &mut cut)));
    }
    let bytes = json_len(&entry);
    Shared { entry, cut, bytes }
}

fn scope_entry(scope: &sfsq::logs::RowScope) -> Shared<ScopeWire> {
    let mut cut = Vec::new();
    let name = scope
        .name
        .as_deref()
        .map(|v| cut_value("scope.name", v, CUT_BYTES, &mut cut));
    let version = scope
        .version
        .as_deref()
        .map(|v| cut_value("scope.version", v, CUT_BYTES, &mut cut));
    let mut attributes = Vec::with_capacity(scope.attributes.len());
    for (key, value) in &scope.attributes {
        let path = format!("scope.attributes.{key}");
        attributes.push((key.clone(), cut_value(&path, value, CUT_BYTES, &mut cut)));
    }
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
    shared_cut: &[(String, u64)],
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
    let mut fields = Vec::with_capacity(row.fields.len());
    for (key, value) in &row.fields {
        fields.push((key.clone(), cut_value(key, value, max, &mut cut)));
    }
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

/// A record on the wire for `record`, with its resource and scope beside
/// it: every value whole and moved, not copied, so a long body is copied
/// only when the answer is serialized. `resource` and `scope` are 0, the
/// answer's one resource and scope.
pub(crate) fn whole_row(row: sfsq::logs::LogRow) -> (RowWire, Vec<(String, String)>, ScopeWire) {
    let mut wire = row_head(&row, 0, 0);
    wire.severity_text = row.severity_text;
    wire.severity_number = row.severity_number;
    wire.event_name = row.event_name;
    wire.body = row.body;
    wire.fields = row.fields;
    let scope = ScopeWire {
        name: row.scope.name,
        version: row.scope.version,
        attributes: row.scope.attributes,
    };
    (wire, row.resource, scope)
}

/// The rows of `page` that fit `max_bytes`, with their tables. The caller
/// ends the page after the rows returned.
pub(crate) fn build(page: &[sfsq::logs::LogRow], max_bytes: usize) -> Built {
    let mut built = Built::default();
    let mut resource_cuts: Vec<Vec<(String, u64)>> = Vec::new();
    let mut scope_cuts: Vec<Vec<(String, u64)>> = Vec::new();
    let mut resource_of: HashMap<&[(String, String)], usize> = HashMap::new();
    let mut scope_of: HashMap<&sfsq::logs::RowScope, usize> = HashMap::new();
    let mut used = 0usize;

    for row in page {
        // A table entry this row adds, not yet in the tables.
        let mut added = 0;
        let new_resource = match resource_of.get(row.resource.as_slice()) {
            Some(&i) => (i, None),
            None => {
                let entry = resource_entry(&row.resource);
                added += entry.bytes + 1;
                (built.resources.len(), Some(entry))
            }
        };
        let new_scope = match scope_of.get(&row.scope) {
            Some(&i) => (i, None),
            None => {
                let entry = scope_entry(&row.scope);
                added += entry.bytes + 1;
                (built.scopes.len(), Some(entry))
            }
        };
        let resource_cut: &[(String, u64)] = match &new_resource.1 {
            Some(entry) => &entry.cut,
            None => &resource_cuts[new_resource.0],
        };
        let scope_cut: &[(String, u64)] = match &new_scope.1 {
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
            // The first row is always returned: cut its own values further
            // until it fits, or to nothing.
            let mut max = CUT_BYTES;
            while used + bytes > max_bytes && max > 0 {
                max /= 4;
                wire = row_wire(row, new_resource.0, new_scope.0, &shared_cut, max);
                bytes = json_len(&wire) + 1 + added;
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

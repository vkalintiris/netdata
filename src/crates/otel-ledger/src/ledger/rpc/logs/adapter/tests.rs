//! Tests for the otel-logs wire adapter ([`super`]) — the pure
//! mapping between the netdata function wire types and the
//! `sfsq::logs` engine; `handler.rs` is its only consumer. Fixtures
//! are synthetic `sfst` values and JSON request bodies; nothing here
//! touches files or a runtime.
//!
//! Not pinned here: `effective_window`'s system-time fallback,
//! `to_result` over a non-empty page (its converters are exercised
//! directly instead), and `humanize_span_s` beyond the one-unit form.
use super::*;

#[test]
fn into_query_maps_histogram_and_anchor_forms() {
    // Empty histogram string → the builder's default field
    // (`severity_text`); a cursor string decodes to its four fields.
    let req: OtelLogsRequest =
        serde_json::from_slice(br#"{"histogram":"","anchor":"100:2:0:3"}"#).unwrap();
    let q = req.into_query().unwrap();
    assert_eq!(q.histogram_field(), "severity_text");
    assert!(matches!(
        q.anchor(),
        Some(Anchor::Cursor(c))
            if c.timestamp_ns == 100 && c.file_seq == 2 && c.part == sfsq::logs::Part::Indexed(0) && c.position == 3
    ));

    // Non-empty histogram is carried through; a bare µs integer becomes
    // an Anchor::Timestamp in nanoseconds.
    let req: OtelLogsRequest =
        serde_json::from_slice(br#"{"histogram":"service","anchor":5000}"#).unwrap();
    let q = req.into_query().unwrap();
    assert_eq!(q.histogram_field(), "service");
    assert!(matches!(q.anchor(), Some(Anchor::Timestamp(5_000_000))));

    // A malformed cursor string is dropped → no anchor (degrade, not
    // fail — the query just starts at the page edge).
    let req: OtelLogsRequest = serde_json::from_slice(br#"{"anchor":"not-a-cursor"}"#).unwrap();
    let q = req.into_query().unwrap();
    assert!(q.anchor().is_none());
}

#[test]
fn into_query_wires_and_validates_full_text_query() {
    // A non-empty `query` is carried onto the engine query verbatim.
    let req: OtelLogsRequest = serde_json::from_slice(br#"{"query":".*GoDaddy.*"}"#).unwrap();
    assert_eq!(req.into_query().unwrap().query(), Some(".*GoDaddy.*"));

    // An empty `query` (the serde default for an omitted field) carries
    // no query.
    let req: OtelLogsRequest = serde_json::from_slice(br#"{}"#).unwrap();
    assert_eq!(req.into_query().unwrap().query(), None);

    // A malformed query regex fails the whole request — validated once
    // here at the boundary, not degraded per file.
    let req: OtelLogsRequest = serde_json::from_slice(br#"{"query":"("}"#).unwrap();
    assert!(req.into_query().is_err());
}

#[test]
fn window_secs_recovers_the_grid_window() {
    // 60 buckets × 15s starting at 1_700_000_000s — window_secs must
    // recover the grid's [start, start + width × buckets) span in whole
    // seconds.
    let after = 1_700_000_000i64;
    let grid = sfst::Grid::new(after * NS_PER_S, 15 * NS_PER_S, 60);
    let win = window_secs(&grid);
    assert_eq!(win, 1_700_000_000..1_700_000_900);
}

#[test]
fn facet_preserves_value_order_and_counts() {
    // FST value order survives verbatim; the facet's `order` is the
    // caller-supplied index, each option's `order` its position within
    // the facet.
    let f = sfst::FacetResult {
        field: "level".into(),
        values: vec![("error".into(), 3), ("info".into(), 5)],
    };
    let wire = facet_from_sfst(7, &f);
    assert_eq!(wire.id, "level");
    assert_eq!(wire.name, "level");
    assert_eq!(wire.order, 7);
    assert_eq!(wire.options.len(), 2);
    assert_eq!(wire.options[0].id, "error");
    assert_eq!(wire.options[0].count, 3);
    assert_eq!(wire.options[0].order, 0);
    assert_eq!(wire.options[1].id, "info");
    assert_eq!(wire.options[1].count, 5);
    assert_eq!(wire.options[1].order, 1);
}

#[test]
fn facet_with_no_values_yields_empty_options() {
    // No values → a well-formed Facet with an empty options list.
    let f = sfst::FacetResult {
        field: "service".into(),
        values: Vec::new(),
    };
    let wire = facet_from_sfst(0, &f);
    assert!(wire.options.is_empty());
}

#[test]
fn histogram_emits_one_datapoint_per_bucket() {
    // 3 buckets × 2 value dimensions + the "(unset)" trailer.
    let t = sfst::Timeline {
        grid: sfst::Grid::new(1_700_000_000 * NS_PER_S, 2 * NS_PER_S, 3),
        dimensions: vec!["error".into(), "info".into()],
        buckets: vec![
            sfst::Bucket {
                counts: vec![1, 4],
                unset: 2,
            },
            sfst::Bucket {
                counts: vec![0, 3],
                unset: 1,
            },
            sfst::Bucket {
                counts: vec![2, 2],
                unset: 0,
            },
        ],
    };

    let h = histogram_from_sfst("level", &t);

    assert_eq!(h.id, "level");
    assert_eq!(h.chart.view.after, 1_700_000_000);
    assert_eq!(h.chart.view.before, 1_700_000_000 + 6);
    assert_eq!(h.chart.view.update_every, 2);
    assert_eq!(h.chart.view.chart_type, "stackedBar");
    assert_eq!(
        h.chart.view.dimensions.ids,
        vec!["error", "info", "(unset)"]
    );
    assert_eq!(
        h.chart.view.dimensions.units,
        vec!["events", "events", "events"]
    );

    // Legacy label shape: leading "time" header, then the value dims,
    // then the "(unset)" trailer.
    assert_eq!(
        h.chart.result.labels,
        vec!["time", "error", "info", "(unset)"]
    );

    let dps = &h.chart.result.data;
    assert_eq!(dps.len(), 3);
    // Each bucket → one DataPoint: one [count, 0, 0] triple per value
    // dim (arp/pa always 0) plus the trailing "(unset)" triple.
    assert_eq!(dps[0].items, vec![[1, 0, 0], [4, 0, 0], [2, 0, 0]]);
    assert_eq!(dps[1].items, vec![[0, 0, 0], [3, 0, 0], [1, 0, 0]]);
    assert_eq!(dps[2].items, vec![[2, 0, 0], [2, 0, 0], [0, 0, 0]]);
}

#[test]
fn histogram_with_zero_buckets_still_well_formed() {
    let t = sfst::Timeline {
        grid: sfst::Grid::new(0, NS_PER_S, 0),
        dimensions: Vec::new(),
        buckets: Vec::new(),
    };
    let h = histogram_from_sfst("severity_text", &t);
    assert!(h.chart.result.data.is_empty());
    // Even with no value dims, the "(unset)" label is part of the
    // dimension list — that's the legacy wire shape's invariant
    // (result.labels = ["time"] + value-dims + ["(unset)"]).
    assert_eq!(h.chart.result.labels, vec!["time", "(unset)"]);
    assert_eq!(h.chart.view.dimensions.ids, vec!["(unset)"]);
}

#[test]
fn empty_logs_data_shapes_a_full_zero_count_envelope() {
    // The empty envelope every degenerate handler path returns (an
    // empty source set via the engine's empty run; a cancelled remote
    // fetch or failed blocking task via `LogsData::empty`) — always
    // shaped by `to_result`, never hand-rolled. The chart contract
    // must hold: real id/title, grid-derived bounds and update_every,
    // the "(unset)" label invariant, one zero DataPoint per bucket,
    // and the three fixed table columns.
    let grid = sfst::Grid::new(1_700_000_000 * NS_PER_S, 15 * NS_PER_S, 4);
    let r = to_result(sfsq::logs::LogsData::empty("severity_text", grid), 200);

    assert_eq!(r.histogram.id, "severity_text");
    assert_eq!(r.histogram.name, "severity_text");
    let view = &r.histogram.chart.view;
    assert_eq!(view.title, "Events distribution by severity_text");
    assert_eq!(view.after, 1_700_000_000);
    assert_eq!(view.before, 1_700_000_000 + 60);
    assert_eq!(view.update_every, 15);
    assert_eq!(view.dimensions.ids, vec!["(unset)"]);
    assert_eq!(r.histogram.chart.result.labels, vec!["time", "(unset)"]);
    let dps = &r.histogram.chart.result.data;
    assert_eq!(dps.len(), 4);
    assert!(dps.iter().all(|dp| dp.items == vec![[0, 0, 0]]));

    let v = serde_json::to_value(&r).unwrap();
    let mut column_keys: Vec<&str> = v["columns"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    column_keys.sort_unstable();
    assert_eq!(column_keys, vec!["cursor", "severity", "timestamp"]);
    assert!(v["facets"].as_array().unwrap().is_empty());
    assert!(v["data"].as_array().unwrap().is_empty());
    assert_eq!(v["items"]["matched"], 0);
    assert_eq!(v["items"]["max_to_return"], 200);
    // Envelope-wide constants, pinned here so the empty envelope stays
    // fully asserted in one place.
    assert_eq!(v["status"], 200);
    assert_eq!(v["progress"], 100);
    assert_eq!(v["v"], 3);
    assert_eq!(v["type"], "table");
    assert_eq!(v["pagination"]["key"], "anchor");
    assert_eq!(v["pagination"]["column"], "cursor");
}

#[test]
fn available_histograms_enumerates_fields_in_order() {
    // The engine already excludes high-card fields, so the converter is
    // a straight enumeration in field order.
    let fields: sfst::FieldTable = vec![
        sfst::FieldEntry {
            name: "level".into(),
            cardinality: 3,
            tier: sfst::FieldTier::Low,
        },
        sfst::FieldEntry {
            name: "host".into(),
            cardinality: 200,
            tier: sfst::FieldTier::Mid,
        },
    ]
    .into();
    let av = available_histograms_from_fields(&fields);
    let names: Vec<&str> = av.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, vec!["level", "host"]);
    assert_eq!(av[0].order, 0);
    assert_eq!(av[1].order, 1);
}

/// Multi-valued fields (repeated keys on one row) join into a single cell
/// in row order with duplicates skipped; the dedicated severity cell takes
/// the last `severity_text` pair. Rows intern a record's scalars (incl.
/// the projected severity) before its `attributes.*`, so on a name clash
/// the attribute's value wins the cell.
#[test]
fn build_table_joins_multivalued_fields_and_keeps_last_severity() {
    let cursor = sfsq::logs::Cursor {
        timestamp_ns: 1_000_000_000,
        file_seq: 1,
        part: sfsq::logs::Part::Indexed(0),
        position: 0,
    };
    let row = sfst::MaterializedRow {
        timestamp_ns: 1_000_000_000,
        fields: vec![
            ("severity_text".into(), "attr-noise".into()),
            ("tags".into(), "a".into()),
            ("tags".into(), "b".into()),
            ("tags".into(), "a".into()), // duplicate — skipped
            ("plain".into(), "x".into()),
            ("severity_text".into(), "ERROR".into()), // last severity_text wins
        ],
    };
    let fields = vec!["tags".to_string(), "plain".to_string()];
    let (_, data) = build_table(&[(cursor, row)], &fields, &BTreeSet::new());

    let rows = serde_json::to_value(&data).unwrap();
    let cells = rows[0].as_array().unwrap();
    // [timestamp, severity, cursor, tags, plain]
    assert_eq!(cells[1], serde_json::json!("ERROR"));
    assert_eq!(cells[3], serde_json::json!("a, b"));
    assert_eq!(cells[4], serde_json::json!("x"));
}

/// A cursor at `timestamp_ns` with fixed file_seq/part/position — the
/// row tests vary only the timestamp.
fn dummy_cursor(timestamp_ns: i64) -> sfsq::logs::Cursor {
    sfsq::logs::Cursor {
        timestamp_ns,
        file_seq: 1,
        part: sfsq::logs::Part::Indexed(0),
        position: 0,
    }
}

/// The cells of one row as `build_table` puts them on the wire.
fn row_cells(
    cursor: &sfsq::logs::Cursor,
    row: sfst::MaterializedRow,
    fields: &[String],
) -> Vec<serde_json::Value> {
    let (_, data) = build_table(&[(*cursor, row)], fields, &BTreeSet::new());
    match serde_json::to_value(&data).unwrap() {
        serde_json::Value::Array(mut rows) => match rows.remove(0) {
            serde_json::Value::Array(cells) => cells,
            other => panic!("a row is not an array: {other}"),
        },
        other => panic!("data is not an array: {other}"),
    }
}

#[test]
fn build_table_dedups_and_preserves_stream_order() {
    let row = sfst::MaterializedRow {
        timestamp_ns: 0,
        fields: vec![
            ("a".into(), "1".into()),
            ("b".into(), "2".into()),
            ("a".into(), "1".into()), // exact duplicate — skipped
            ("a".into(), "3".into()), // new value — appended after "1"
        ],
    };
    let cells = row_cells(&dummy_cursor(0), row, &["a".to_string(), "b".to_string()]);
    assert_eq!(cells[3], serde_json::json!("1, 3"));
    assert_eq!(cells[4], serde_json::json!("2"));
}

#[test]
fn build_table_row_layout_join_severity_and_missing() {
    let cursor = dummy_cursor(5_000); // 5 µs
    let row = sfst::MaterializedRow {
        timestamp_ns: 5_000,
        fields: vec![
            ("severity_text".into(), "noise".into()),
            ("severity_text".into(), "ERROR".into()), // last wins
            ("tags".into(), "a".into()),
            ("tags".into(), "b".into()),
        ],
    };
    let fields = vec!["tags".to_string(), "absent".to_string()];
    let cells = row_cells(&cursor, row, &fields);
    // [timestamp_µs, severity, cursor, tags, absent]
    assert_eq!(cells.len(), 5);
    assert_eq!(cells[0], serde_json::json!(5)); // 5_000 ns / 1_000
    assert_eq!(cells[1], serde_json::json!("ERROR")); // last severity_text
    assert_eq!(cells[2], serde_json::json!(cursor.encode()));
    assert_eq!(cells[3], serde_json::json!("a, b")); // multi-value join
    assert_eq!(cells[4], serde_json::Value::Null); // absent field
}

#[test]
fn take_partition_keys_decodes_hex_skips_garbage_and_removes_key() {
    let mut req: OtelLogsRequest = serde_json::from_slice(
        br#"{"selections":{"__streams":["000000000000002a","ff","nothex"],"level":["error"]}}"#,
    )
    .unwrap();
    let hashes = req.take_partition_keys();
    // 0x2a = 42, 0xff = 255; the non-hex entry is skipped, not fatal.
    assert_eq!(hashes, vec![42, 255]);
    // The reserved key is consumed so the engine never sees it as a facet;
    // a genuine facet selection is left intact.
    assert!(!req.selections.contains_key("__streams"));
    assert_eq!(
        req.selections.get("level"),
        Some(&vec!["error".to_string()])
    );
}

#[test]
fn take_partition_keys_absent_selection_is_all() {
    let mut req: OtelLogsRequest = serde_json::from_slice(br#"{}"#).unwrap();
    // No selection → empty vec → Query reads it as "all streams".
    assert!(req.take_partition_keys().is_empty());
}

#[test]
fn stream_required_params_builds_all_default_selected_selector() {
    // Build neutral PartitionStats (opaque content_meta) — `stream_required_params`
    // decodes and sorts them, so this exercises the real codec + display path.
    let enc = |ns: &str, name: &str| {
        otel_logs_identity::encode_content_meta(&ServiceStream::new(ns, name)).unwrap()
    };
    let stats = vec![
        PartitionStat {
            partition_key: 0x2a,
            content_meta: enc("prod", "api"),
            total_size: 2048,
            file_count: 2,
            min_timestamp_s: Some(100),
            max_timestamp_s: Some(160),
        },
        PartitionStat {
            partition_key: 0,
            content_meta: enc("", ""),
            total_size: 0,
            file_count: 1,
            min_timestamp_s: None,
            max_timestamp_s: None,
        },
    ];
    let rp = stream_required_params(stats);
    assert_eq!(rp.len(), 1);
    match &rp[0] {
        RequiredParam::MultiSelection(ms) => {
            assert_eq!(ms.id, "__streams");
            assert_eq!(ms.type_, "multiselect");
            assert_eq!(ms.options.len(), 2);
            // Options are sorted by (namespace, name): the absent-namespace
            // ("","") stream sorts before ("prod","api"). This guards the decode
            // + sort the adapter performs over the substrate's partition_key-ordered fold.
            assert_eq!(ms.options[0].name, "(unattributed)");
            assert_eq!(ms.options[1].name, "prod/api");
            // Every option pre-selected so the default view spans all streams.
            assert!(ms.options.iter().all(|o| o.default_selected));
            // Option id is the ns_hash as 16-digit lowercase hex.
            let api = ms.options.iter().find(|o| o.name == "prod/api").unwrap();
            assert_eq!(api.id, "000000000000002a");
            assert_eq!(api.pill, "2.0 KiB");
            assert_eq!(api.info, "2 files · spans 1m");
            // An all-empty stream renders explicitly, not as a blank label.
            let empty = ms
                .options
                .iter()
                .find(|o| o.id == "0000000000000000")
                .unwrap();
            assert_eq!(empty.name, "(unattributed)");
            assert_eq!(empty.info, "1 file");
        }
    }
}

#[test]
fn stream_required_params_empty_when_no_streams() {
    // No streams → no selector at all (empty `required_params`), not an
    // empty multiselect control.
    assert!(stream_required_params(Vec::new()).is_empty());
}

#[test]
fn humanize_bytes_uses_binary_units() {
    // 1024-step binary units, one decimal; below 1 KiB the plain byte
    // count with no fraction.
    assert_eq!(humanize_bytes(0), "0 B");
    assert_eq!(humanize_bytes(512), "512 B");
    assert_eq!(humanize_bytes(2048), "2.0 KiB");
    assert_eq!(humanize_bytes(1024 * 1024 * 3 / 2), "1.5 MiB");
}

#[test]
fn build_table_single_value_is_bare_and_no_severity_is_null() {
    let cursor = dummy_cursor(0);
    let row = sfst::MaterializedRow {
        timestamp_ns: 0,
        fields: vec![("host".into(), "api-1".into())],
    };
    let cells = row_cells(&cursor, row, &["host".to_string()]);
    assert_eq!(cells[1], serde_json::Value::Null); // no severity_text
    assert_eq!(cells[3], serde_json::json!("api-1")); // single value, not joined
}

/// The column schema `build_columns` replaced: a JSON object built by
/// keyed insertion (a repeated key keeps its first position and takes the
/// later value). Kept as the reference the new shaping must match byte for
/// byte.
fn dense_columns(fields: &[String], facetable: &BTreeSet<&str>) -> serde_json::Value {
    use serde_json::json;

    let mut columns = serde_json::Map::new();
    columns.insert(
        "timestamp".into(),
        json!({ "index": 0, "id": "timestamp", "name": "Timestamp", "type": "timestamp",
                "visible": true, "sortable": false, "filter": "none",
                "valueOptions": { "transform": "datetime_usec", "decimal_points": 0 } }),
    );
    columns.insert(
        "severity".into(),
        json!({ "index": 1, "id": "severity", "name": "Severity",
                "type": "string", "visible": false, "sortable": false, "filter": "none" }),
    );
    columns.insert(
        "cursor".into(),
        json!({ "index": 2, "id": "cursor", "name": "cursor", "type": "string",
                "visible": false, "sortable": false, "filter": "none", "unique_key": true }),
    );
    for (i, name) in fields.iter().enumerate() {
        let filter = if facetable.contains(name.as_str()) {
            "facet"
        } else {
            "none"
        };
        columns.insert(
            name.clone(),
            json!({ "index": 3 + i, "id": name, "name": name, "type": "string",
                    "visible": false, "sortable": false, "filter": filter }),
        );
    }
    serde_json::Value::Object(columns)
}

/// The table shaping `build_table` replaced: a lookup of every column in
/// each row and a dense `Value` per cell. Kept as the reference the new
/// shaping must match byte for byte.
fn dense_table(
    rows: &[(Cursor, sfst::MaterializedRow)],
    fields: &[String],
    facetable: &BTreeSet<&str>,
) -> (serde_json::Value, serde_json::Value) {
    use serde_json::{Value, json};

    let columns = dense_columns(fields, facetable);
    let mut data = Vec::new();
    for (cursor, row) in rows {
        let mut lookup: HashMap<&str, Vec<&str>> = HashMap::new();
        for (k, v) in &row.fields {
            let vals = lookup.entry(k.as_str()).or_default();
            if !vals.contains(&v.as_str()) {
                vals.push(v.as_str());
            }
        }
        let cell = |name: &str| match lookup.get(name) {
            Some(vals) if vals.len() == 1 => json!(vals[0]),
            Some(vals) => json!(vals.join(", ")),
            None => Value::Null,
        };
        let severity = match lookup.get("severity_text").and_then(|v| v.last()) {
            Some(v) => json!(v),
            None => Value::Null,
        };
        let mut cells: Vec<Value> = Vec::with_capacity(3 + fields.len());
        cells.push(json!(cursor.timestamp_ns / 1_000));
        cells.push(severity);
        cells.push(json!(cursor.encode()));
        cells.extend(fields.iter().map(|f| cell(f)));
        data.push(Value::Array(cells));
    }
    (columns, Value::Array(data))
}

#[test]
fn build_table_matches_dense_shaping() {
    // Generated pages: multi-valued fields with repeated values, fields
    // missing from rows, pairs naming no column, rows with no pairs,
    // repeated column names, and the fixed names (`timestamp`,
    // `severity`, `cursor`) and `severity_text` used as field names.
    let names = [
        "a",
        "b",
        "c",
        "d",
        "timestamp",
        "severity",
        "cursor",
        "severity_text",
        "x.y",
        "q\"uote",
    ];
    let values = ["1", "2", "3", "ERROR", "", "a, b", "é\n"];
    // A deterministic LCG: reproducible cases without a random-number
    // dependency.
    let mut state = 11u64;
    let mut next = |below: usize| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 33) % below as u64) as usize
    };

    for case in 0..400 {
        let fields: Vec<String> = (0..next(9))
            .map(|_| names[next(names.len())].to_string())
            .collect();
        let rows: Vec<(Cursor, sfst::MaterializedRow)> = (0..next(5))
            .map(|r| {
                let pairs = if next(5) == 0 { 0 } else { next(12) };
                let fields = (0..pairs)
                    .map(|_| {
                        (
                            names[next(names.len())].to_string(),
                            values[next(values.len())].to_string(),
                        )
                    })
                    .collect();
                let cursor = Cursor {
                    timestamp_ns: 1_700_000_000_123_456_789 + r as i64 * 1_001,
                    file_seq: case,
                    part: sfsq::logs::Part::Indexed(r as u32),
                    position: r as u32,
                };
                (
                    cursor,
                    sfst::MaterializedRow {
                        timestamp_ns: cursor.timestamp_ns,
                        fields,
                    },
                )
            })
            .collect();
        let facetable: BTreeSet<&str> = names.iter().copied().filter(|_| next(2) == 0).collect();

        let expected = serde_json::to_vec(&dense_table(&rows, &fields, &facetable)).unwrap();
        let got = serde_json::to_vec(&build_table(&rows, &fields, &facetable)).unwrap();
        assert_eq!(
            String::from_utf8(got).unwrap(),
            String::from_utf8(expected).unwrap(),
            "case {case}: fields {fields:?}, rows {rows:?}"
        );
    }
}

#[test]
fn build_table_repeated_column_name_fills_every_such_column() {
    // A name carried by two columns gets the same cell in both.
    let row = sfst::MaterializedRow {
        timestamp_ns: 0,
        fields: vec![("b".into(), "2".into()), ("a".into(), "1".into())],
    };
    let fields = ["a", "b", "a", "c", "a"].map(String::from);
    let cells = row_cells(&dummy_cursor(0), row, &fields);
    assert_eq!(
        cells[3..],
        [
            serde_json::json!("1"),
            serde_json::json!("2"),
            serde_json::json!("1"),
            serde_json::Value::Null,
            serde_json::json!("1"),
        ]
    );
}

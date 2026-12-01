use super::*;

fn id(timestamp_ns: i64) -> RecordId {
    RecordId {
        timestamp_ns,
        file: file_registry::FileId::new(
            file_registry::Identity::new(
                file_registry::MachineId::new(uuid::Uuid::from_u128(1)).unwrap(),
                file_registry::InstanceId::new(uuid::Uuid::from_u128(2)).unwrap(),
            ),
            0,
            1,
            0,
        ),
        rank: 0,
    }
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in list {
        out.push((k.to_string(), v.to_string()));
    }
    out
}

fn empty(t: i64) -> LogRow {
    LogRow::new(id(t), Vec::new(), Columns::default())
}

// Stored pairs go to the resource, the scope, the named members or the
// fields by their paths; the level comes from the number, else the text.
/// Stored pairs, the per-row columns, and the row they make.
type Case = (Vec<(String, String)>, Columns, LogRow);

#[test]
fn stored_pairs_split_into_a_row() {
    let cases: BTreeMap<&str, Case> = BTreeMap::from([
        (
            "every place a pair can go",
            (
                pairs(&[
                    ("resource.attributes.service.name", "checkout"),
                    ("scope.name", "lib"),
                    ("scope.version", "1.2"),
                    ("scope.attributes.k", "v"),
                    ("severity_number", "30"),
                    ("severity_text", "Warning"),
                    ("event_name", "e"),
                    ("body.user.name", "x"),
                    ("attributes.tags[]", "a"),
                    ("attributes.tags[]", "b"),
                ]),
                Columns {
                    observed_ns: Some(7),
                    trace_id: Some(sfst::TraceId::from([1; 16])),
                    span_id: Some(sfst::SpanId::UNSET),
                    flags: Some(1),
                },
                LogRow {
                    observed_ns: Some(7),
                    trace_id: Some(sfst::TraceId::from([1; 16])),
                    flags: Some(1),
                    level: Some(RowLevel::Level(Level::Warn)),
                    resource: pairs(&[("service.name", "checkout")]),
                    scope: RowScope {
                        name: Some("lib".to_string()),
                        version: Some("1.2".to_string()),
                        attributes: pairs(&[("k", "v")]),
                    },
                    severity_text: Some("Warning".to_string()),
                    severity_number: Some("30".to_string()),
                    event_name: Some("e".to_string()),
                    fields: pairs(&[
                        ("body.user.name", "x"),
                        ("attributes.tags[]", "a"),
                        ("attributes.tags[]", "b"),
                    ]),
                    ..empty(5)
                },
            ),
        ),
        (
            "a time that is the observed time, an unknown severity",
            (
                pairs(&[("severity_text", "loud"), ("body", "hello")]),
                Columns {
                    observed_ns: Some(5),
                    ..Columns::default()
                },
                LogRow {
                    time_source: TimeSource::Observed,
                    observed_ns: Some(5),
                    level: Some(RowLevel::Unknown),
                    severity_text: Some("loud".to_string()),
                    body: Some("hello".to_string()),
                    ..empty(5)
                },
            ),
        ),
        (
            "a second body stays among the fields",
            (
                pairs(&[("severity_number", "17"), ("body", "a"), ("body", "b")]),
                Columns::default(),
                LogRow {
                    level: Some(RowLevel::Level(Level::Error)),
                    severity_number: Some("17".to_string()),
                    body: Some("a".to_string()),
                    fields: pairs(&[("body", "b")]),
                    ..empty(5)
                },
            ),
        ),
    ]);
    for (name, (stored, columns, expected)) in cases {
        assert_eq!(LogRow::new(id(5), stored, columns), expected, "{name}");
    }
}

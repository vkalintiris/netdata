// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines that are written, from the format strings of the C senders, and that they are read back.

use std::num::NonZeroU32;

use nd_base::{Algorithm, ChartType, SnFlags};
use nd_plugin_proto::Command;
use nd_plugin_proto::command::*;
use nd_plugin_proto::write::{
    self, Encodings, ReplayEndLine, ReplayFormat, ReplayWriter, SetValue, Value,
};

use crate::read::child;

fn written(f: impl FnOnce(&mut Vec<u8>)) -> String {
    let mut out = Vec::new();
    f(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn a_chart_is_written_as_in_c_and_read_back() {
    let chart = write::ChartDefinition {
        id: b"a.b",
        name: b"",
        title: b"A title",
        units: b"ms",
        family: b"f",
        context: b"c",
        chart_type: ChartType::Area,
        priority: 7,
        update_every: 1,
        options: ChartOptions {
            store_first: true,
            ..Default::default()
        },
        plugin: b"p",
        module: b"",
    };
    let line = written(|o| write::chart(o, Encodings::metrics(false), Some(10), &chart));
    assert_eq!(
        line,
        "CHART SLOT:0xA \"a.b\" \"\" \"A title\" \"ms\" \"f\" \"c\" \"area\" 7 1 \" store_first \" \"p\" \"\"\n"
    );
    let Command::Chart(parsed) = child(&line) else {
        panic!()
    };
    assert_eq!(
        (parsed.title, parsed.priority, parsed.module),
        (&b"A title"[..], 7, Some(&b""[..]))
    );
}

#[test]
fn a_dimension_is_written_as_in_c_and_read_back() {
    let dimension = write::DimensionDefinition {
        id: b"d",
        name: b"D",
        algorithm: Algorithm::Incremental,
        multiplier: -8,
        divisor: 1000,
        obsolete: false,
        hidden: true,
        no_reset_detection: false,
        value_type: ValueType::Int,
    };
    let line = written(|o| write::dimension(o, Encodings::metrics(false), None, &dimension));
    assert_eq!(
        line,
        "DIMENSION \"d\" \"D\" \"incremental\" -8 1000 \" hidden  type=int\"\n"
    );
    let Command::Dimension(parsed) = child(&line) else {
        panic!()
    };
    assert_eq!(
        (parsed.multiplier, parsed.hidden, parsed.value_type),
        (-8, true, Some(ValueType::Int))
    );
}

#[test]
fn labels_are_written_as_in_c() {
    assert_eq!(
        written(|o| write::chart_label(o, b"k", b"v", 1)),
        "CLABEL \"k\" \"v\" 1\n"
    );
    assert_eq!(written(write::chart_label_commit), "CLABEL_COMMIT\n");
    assert_eq!(
        written(|o| write::host_label(o, b"k", 2, b"a b")),
        "LABEL \"k\" = 2 \"a b\"\n"
    );
    assert_eq!(written(write::overwrite_labels), "OVERWRITE labels\n");
}

#[test]
fn a_variable_is_written_as_in_c() {
    let host = written(|o| write::variable(o, write::VariableKind::Host, b"v", 2.5));
    assert_eq!(host, "VARIABLE HOST v = 2.5000000\n");
}

#[test]
fn the_end_of_a_definition_is_written_as_in_c() {
    assert_eq!(
        written(|o| write::chart_definition_end(o, 1, 2, 3)),
        "CHART_DEFINITION_END 1 2 3\n"
    );
}

#[test]
fn the_points_of_a_child_are_written_as_in_c() {
    let b64 = Encodings::metrics(true);
    let line = written(|o| {
        write::begin2(
            o,
            b64,
            Some(1),
            b"a.b",
            Value::Unsigned(1),
            Value::Unsigned(64),
            Value::Same,
        );
    });
    assert_eq!(line, "BEGIN2 SLOT:#B 'a.b' #B #BA #\n");
    let line = written(|o| {
        write::set2(
            o,
            Encodings::metrics(false),
            None,
            b"d",
            Value::Signed(-1),
            Value::Double(0.5),
            SnFlags::NONE,
        );
    });
    assert_eq!(line, "SET2 'd' -0x1 0.5 ''\n");
    let line = written(|o| {
        write::set2(
            o,
            b64,
            None,
            b"d",
            Value::Raw(b"7"),
            Value::Same,
            EMPTY_SLOT,
        )
    });
    assert_eq!(line, "SET2 'd' 7 # E\n");
    assert_eq!(written(write::end2), "END2\n");
}

#[test]
fn a_collection_is_written_as_in_c() {
    assert_eq!(written(|o| write::begin(o, b"a.b", 5)), "BEGIN \"a.b\" 5\n");
    assert_eq!(
        written(|o| write::set(o, b"d", write::SetValue::Float(1.25))),
        "SET \"d\" = 1.25\n"
    );
    assert_eq!(written(write::end), "END\n");
}

/// One answer with every kind of line.
fn answer(format: ReplayFormat) -> String {
    let mut out = ReplayWriter::new(format);
    out.begin_chart(5, b"system.cpu");
    out.begin_point(5, 1000, 1001, 1002);
    let both = SnFlags::NOT_ANOMALOUS.with(SnFlags::RESET);
    out.set(1, b"user", 1.5, both);
    out.set(2, b"system", f64::NAN, EMPTY_SLOT);
    out.set(3, b"idle", -2.0, SnFlags::NONE);
    out.dimension_state(1, b"user", 1_000_000, SetValue::Int(-3), 1.5, 2.0);
    out.dimension_state(4, b"load", 1_000_000, SetValue::Float(0.5), 1.5, f64::NAN);
    out.chart_state(1_000_000, 2_000_000);
    out.end(&ReplayEndLine {
        update_every: 1,
        first_entry: 2,
        last_entry: 3,
        start_streaming: true,
        after: 4,
        before: 5,
        now: 6,
    });
    String::from_utf8(out.into_text()).unwrap()
}

const ALL: ReplayFormat = ReplayFormat {
    slots: true,
    ieee754: true,
    anomaly_bit: true,
};

#[test]
fn replication_is_written_as_in_c_in_both_encodings() {
    assert_eq!(
        answer(ReplayFormat::default()),
        "RBEGIN 'system.cpu'\n\
         RBEGIN '' 1000 1001 1002\n\
         RSET \"user\" 1.5 R\n\
         RSET \"system\" null E\n\
         RSET \"idle\" -2 ''\n\
         RDSTATE 'user' 1000000 -3 1.5 2\n\
         RDSTATE 'load' 1000000 0.5 1.5 null\n\
         RSSTATE 1000000 2000000\n\
         REND 1 2 3 true  4 5 6\n"
    );
    let encoded = answer(ALL);
    assert!(encoded.starts_with(
        "RBEGIN SLOT:#F 'system.cpu'\nRBEGIN SLOT:#F '' #Po #Pp #Pq\nRSET SLOT:#B \"user\" @"
    ));
    assert!(encoded.contains(" AR\n") && encoded.contains("RDSTATE SLOT:#B 'user' #D0JA -#D "));
    assert!(encoded.ends_with("REND #B #C #D true  #E #F #G\n"));
}

#[test]
fn a_chart_without_points_and_an_unknown_one_are_answered_too() {
    let mut out = ReplayWriter::new(ReplayFormat {
        slots: true,
        ..ReplayFormat::default()
    });
    out.begin_chart(2, b"c");
    out.end(&ReplayEndLine::default());
    out.unknown_chart(b"no.chart", 77);
    assert_eq!(
        String::from_utf8_lossy(out.text()),
        "RBEGIN SLOT:2 'c'\nREND 0 0 0 false 0 0 0\n\
         RBEGIN SLOT:0 'no.chart'\nREND 0 0 0 true  0 0 77\n"
    );
}

#[test]
fn replication_is_read_back_whatever_both_sides_agreed_on() {
    for number in 0..8 {
        let format = ReplayFormat {
            slots: number & 1 != 0,
            ieee754: number & 2 != 0,
            anomaly_bit: number & 4 != 0,
        };
        let slot = |slot| NonZeroU32::new(slot).filter(|_| format.slots);
        let text = answer(format);
        let commands: Vec<_> = text.split_inclusive('\n').map(child).collect();
        let [
            Command::ReplayBegin(chart),
            Command::ReplayBegin(point),
            sets @ ..,
            Command::ReplayDimensionState(user),
            Command::ReplayDimensionState(load),
            Command::ReplayChartState(state),
            Command::ReplayEnd(end),
        ] = commands.as_slice()
        else {
            panic!("{text}")
        };
        assert_eq!(
            (chart.slot, chart.id, chart.window),
            (slot(5), Some(&b"system.cpu"[..]), None)
        );
        assert_eq!(
            (point.slot, point.id, point.window, point.child_now),
            (slot(5), None, Some((1000, 1001)), Some(1002))
        );

        let sets: Vec<_> = sets
            .iter()
            .map(|set| match set {
                Command::ReplaySet(set) => (set.slot, set.dimension.unwrap(), set.sample()),
                other => panic!("{other:?}"),
            })
            .collect();
        let anomaly = if format.anomaly_bit {
            SnFlags::NOT_ANOMALOUS
        } else {
            SnFlags::NONE
        };
        assert_eq!(
            [sets[0], sets[2]],
            [
                (slot(1), &b"user"[..], (1.5, anomaly.with(SnFlags::RESET))),
                (slot(3), &b"idle"[..], (-2.0, SnFlags::NONE)),
            ]
        );
        assert_eq!(sets.len(), 3);
        assert_eq!((sets[1].0, sets[1].1), (slot(2), &b"system"[..]));
        assert!(sets[1].2.0.is_nan() && sets[1].2.1 == EMPTY_SLOT);

        assert_eq!(
            (user.slot, user.dimension, user.last_collected_ut),
            (slot(1), Some(&b"user"[..]), 1_000_000)
        );
        assert_eq!(user.last_collected_value.as_i64(), -3);
        assert_eq!(
            (user.last_calculated_value, user.last_stored_value),
            (1.5, 2.0)
        );
        assert_eq!(load.last_collected_value.as_f64(), 0.5);
        assert!(load.last_stored_value.is_nan());
        assert_eq!(
            (state.last_collected_ut, state.last_updated_ut),
            (1_000_000, 2_000_000)
        );
        let expected = ReplayEnd {
            update_every: 1,
            first_entry: 2,
            last_entry: 3,
            start_streaming: true,
            first_requested: 4,
            last_requested: 5,
            child_world_time: Some(6),
        };
        assert_eq!(*end, expected);
    }
}

#[test]
fn functions_are_written_as_in_c() {
    let f = write::FunctionDefinition {
        name: b"top",
        timeout_s: 10,
        help: b"h",
        tags: b"t",
        access: Access(0x13),
        priority: 100,
        version: 3,
    };
    assert_eq!(
        written(|o| write::function(o, &f)),
        "FUNCTION GLOBAL \"top\" 10 \"h\" \"t\" 0x13 100 3\n"
    );
    let line = written(write::config_function);
    let Command::Function(config) = child(&line) else {
        panic!()
    };
    assert_eq!(
        (config.name, config.timeout_s, config.priority),
        (&b"config"[..], 120, 1000)
    );
    assert_eq!(
        written(|o| write::function_del(o, b"top")),
        "FUNCTION_DEL GLOBAL \"top\"\n"
    );
}

#[test]
fn results_and_progress_are_written_as_in_c() {
    let result = written(|o| write::function_result(o, b"tx", 200, b"text/plain", 9, b"body"));
    assert_eq!(
        result,
        "FUNCTION_RESULT_BEGIN \"tx\" 200 \"text/plain\" 9\nbody\nFUNCTION_RESULT_END\n"
    );
    assert_eq!(
        written(|o| write::progress(o, b"tx", 1, 2)),
        "FUNCTION_PROGRESS 'tx' 1 2\n"
    );
}

#[test]
fn the_ids_of_a_node_and_json_are_written_as_in_c() {
    assert_eq!(
        written(|o| write::claimed_id(o, b"g", "")),
        "CLAIMED_ID 'g' 'NULL'\n"
    );
    assert_eq!(
        written(|o| write::node_id(o, "c", "n", "u")),
        "NODE_ID 'c' 'n' 'u'\n"
    );
    let json = written(|o| write::json(o, JsonKind::StreamPath, b"{}"));
    assert_eq!(json, "JSON STREAM_PATH\n{}\nJSON_PAYLOAD_END\n");
}

#[test]
fn what_a_parent_asks_is_written_as_in_c() {
    let call = write::FunctionCall {
        transaction: b"tx",
        timeout_s: 9,
        function: b"f",
        access: Access(1),
        source: b"",
    };
    let line = written(|o| write::call_function(o, &call, Some(("application/json", b"{}"))));
    assert_eq!(
        line,
        "FUNCTION_PAYLOAD tx 9 \"f\" \"0x1\" \"\" \"application/json\"\n{}\nFUNCTION_PAYLOAD_END\n"
    );
    assert_eq!(
        written(|o| write::call_cancel(o, b"tx")),
        "FUNCTION_CANCEL tx\n"
    );
    assert_eq!(
        written(|o| write::call_progress(o, b"tx")),
        "FUNCTION_PROGRESS tx\n"
    );
    assert_eq!(written(write::quit), "QUIT\n");
}

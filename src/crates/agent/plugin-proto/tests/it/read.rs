// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines of plugins and children, read into commands. Keyword behaviour is that of `pluginsd_parser.c`,
//! `pluginsd_replication.c`, `pluginsd_functions.c` and `pluginsd_dyncfg.c`.

use nd_base::{Algorithm, ChartType, SnFlags};
use nd_plugin_proto::command::*;
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use nd_plugin_proto::{
    BodyKind, Command, Encoded, Error, Event, LineBuffer, ParentParser, Parser, Repertoire,
};

fn parse(repertoire: Repertoire, line: &str) -> Result<Command<'_>, Error> {
    match Parser::new(repertoire).parse(line.as_bytes())? {
        Some(Event::Command(command)) => Ok(command),
        other => panic!("{line:?}: {other:?}"),
    }
}

fn plugin(line: &str) -> Command<'_> {
    parse(Repertoire::Plugins, line).unwrap()
}

pub fn child(line: &str) -> Command<'_> {
    parse(Repertoire::Streaming, line).unwrap()
}

fn rejected(line: &str) -> bool {
    matches!(
        parse(Repertoire::Plugins, line),
        Err(Error::Malformed { .. })
    ) || matches!(
        parse(Repertoire::Streaming, line),
        Err(Error::Malformed { .. })
    )
}

#[test]
fn what_a_chart_leaves_out_has_its_default() {
    let Command::Chart(c) = plugin("CHART a.b.c\n") else {
        panic!()
    };
    assert_eq!((c.kind, c.id, c.name), (&b"a"[..], &b"b.c"[..], None));
    assert_eq!(
        (c.title, c.units, c.family),
        (&b""[..], &b"unknown"[..], None)
    );
    assert_eq!(
        (c.chart_type, c.priority, c.update_every),
        (ChartType::Line, 1000, None)
    );
    assert_eq!(
        (c.options, c.plugin, c.module, c.slot),
        (None, None, None, None)
    );
}

#[test]
fn every_word_of_a_chart_is_read() {
    let line = "CHART SLOT:#B t.i t.n 'T' '' f c stacked 5 99999999999 'obsolete hidden' p m\n";
    let Command::Chart(c) = plugin(line) else {
        panic!()
    };
    assert_eq!(
        (c.slot.map(|s| s.get()), c.name, c.units),
        (Some(1), Some(&b"n"[..]), &b""[..])
    );
    assert_eq!(
        (c.chart_type, c.priority, c.update_every),
        (ChartType::Stacked, 5, Some(-1))
    );
    assert_eq!(
        c.options,
        Some(ChartOptions {
            obsolete: true,
            hidden: true,
            store_first: false
        })
    );
    assert_eq!((c.plugin, c.module), (Some(&b"p"[..]), Some(&b"m"[..])));
}

#[test]
fn a_chart_named_as_its_id_or_as_nothing_has_no_name() {
    for name in ["i", "t.i", "null", "(NULL)", "''", "t."] {
        let line = format!("CHART t.i {name}\n");
        let Command::Chart(c) = plugin(&line) else {
            panic!()
        };
        assert_eq!(c.name, None, "{name}");
    }
}

#[test]
fn a_chart_needs_a_type_and_an_id() {
    for line in [
        "CHART\n",
        "CHART type\n",
        "CHART .id\n",
        "CHART type.\n",
        "CHART SLOT:1\n",
    ] {
        assert!(rejected(line), "{line}");
    }
}

#[test]
fn what_a_dimension_leaves_out_has_its_default() {
    let Command::Dimension(d) = plugin("DIMENSION x\n") else {
        panic!()
    };
    assert_eq!(
        (d.name, d.algorithm, d.multiplier, d.divisor),
        (None, Algorithm::Absolute, 1, 1)
    );
    assert_eq!(
        (d.obsolete, d.hidden, d.no_reset_detection, d.value_type),
        (false, false, false, None)
    );
    assert!(rejected("DIMENSION ''\n"));
}

#[test]
fn every_word_of_a_dimension_is_read() {
    let Command::Dimension(d) =
        plugin("DIMENSION SLOT:0 x '' incremental 0 -0x10 'nooverflow type=float'\n")
    else {
        panic!()
    };
    assert_eq!(
        (d.slot, d.name, d.multiplier, d.divisor),
        (None, Some(&b""[..]), 1, -16)
    );
    assert_eq!(
        (d.algorithm, d.no_reset_detection),
        (Algorithm::Incremental, true)
    );
    assert_eq!(d.value_type, Some(ValueType::Float));
}

#[test]
fn a_slot_above_the_cap_is_consumed_but_unusable() {
    let Command::Set(set) = plugin("SET SLOT:65536 x = 1\n") else {
        panic!()
    };
    assert_eq!((set.slot, set.dimension), (None, &b"x"[..]));
    let Command::Begin(begin) = plugin("BEGIN SLOT:1000000\n") else {
        panic!()
    };
    assert_eq!(
        (begin.slot.map(|s| s.get()), begin.id),
        (Some(1_000_000), None)
    );
}

#[test]
fn begin_set_and_end_need_only_their_names() {
    let Command::Begin(b) = plugin("BEGIN t.i -5\n") else {
        panic!()
    };
    assert_eq!((b.id, b.microseconds), (Some(&b"t.i"[..]), 0));
    let Command::Set(s) = plugin("SET d =\n") else {
        panic!()
    };
    assert_eq!(s.value, None);
    assert_eq!(
        plugin("END\n"),
        Command::End(End {
            tv_sec: 0,
            tv_usec: 0,
            pending_next: false
        })
    );
    assert_eq!(
        plugin("END 10 20 1\n"),
        Command::End(End {
            tv_sec: 10,
            tv_usec: 20,
            pending_next: true
        })
    );
    assert!(rejected("BEGIN\n"));
    assert!(rejected("SET\n"));
}

#[test]
fn a_hash_in_a_point_stands_for_the_number_before_it() {
    let Command::Begin2(b) = child("BEGIN2 SLOT:#C 'a.b' 1 0x10 #\n") else {
        panic!()
    };
    assert_eq!(
        (b.id, b.update_every.as_time(), b.end_time.as_time()),
        (&b"a.b"[..], 1, 16)
    );
    assert_eq!((b.wall_clock(16), b.wall_clock_time.raw()), (16, &b"#"[..]));

    let Command::Set2(s) = child("SET2 'd' #K # AR\n") else {
        panic!()
    };
    let flags = SnFlags::NOT_ANOMALOUS.with(SnFlags::RESET);
    assert_eq!(
        s.sample(false),
        Sample {
            collected: Collected::Int(10),
            value: 10.0,
            flags
        }
    );
    assert_eq!((s.value, s.value_raw), (None, &b"#"[..]));
}

#[test]
fn a_point_that_is_no_number_or_marked_empty_is_a_gap() {
    for line in ["SET2 d 1 nan A\n", "SET2 d 1 1 AE\n", "SET2 d 1 inf ''\n"] {
        let Command::Set2(s) = child(line) else {
            panic!()
        };
        let sample = s.sample(true);
        assert!(
            sample.value.is_nan() && sample.flags == EMPTY_SLOT,
            "{line}"
        );
    }
}

#[test]
fn the_lines_of_a_point_need_all_their_words() {
    assert_eq!(child("END2\n"), Command::End2);
    for line in ["BEGIN2 a 1 2\n", "SET2 d 1 1\n", "SET2 '' 1 1 A\n"] {
        assert!(rejected(line), "{line}");
    }
}

#[test]
fn a_variable_is_of_the_host_only_if_it_says_so() {
    let Command::Variable(v) = plugin("VARIABLE HOST v = 3\n") else {
        panic!()
    };
    assert_eq!(
        (v.scope, v.name, v.value),
        (VariableScope::Host, &b"v"[..], Some(Encoded(b"3")))
    );
    let Command::Variable(v) = plugin("VARIABLE v\n") else {
        panic!()
    };
    assert_eq!((v.scope, v.value), (VariableScope::Current, None));
    assert!(rejected("VARIABLE CHART\n"));
}

#[test]
fn a_chart_label_needs_its_source_but_may_be_empty() {
    let Command::ChartLabel(l) = plugin("CLABEL k '' 2\n") else {
        panic!()
    };
    assert_eq!((l.name, l.value, l.source), (&b"k"[..], &b""[..], 2));
    assert!(rejected("CLABEL k v\n"));
}

#[test]
fn a_host_label_goes_to_the_end_of_its_line_up_to_a_limit() {
    let Command::HostLabel(l) = plugin("LABEL k 1 a  b c\n") else {
        panic!()
    };
    assert_eq!((l.source, l.value.as_ref()), (1, &b"a b c"[..]));
    assert!(rejected("LABEL k 1\n"));

    let long = format!("LABEL k 1 {} {}\n", "x".repeat(20_000), "y");
    let Command::HostLabel(l) = plugin(&long) else {
        panic!()
    };
    assert_eq!(l.value.len(), nd_plugin_proto::LINE_MAX);
}

#[test]
fn what_a_function_leaves_out_has_its_default() {
    let Command::Function(f) = plugin("FUNCTION GLOBAL \"top\" 0 \"help\"\n") else {
        panic!()
    };
    assert_eq!(
        (f.global, f.name, f.timeout_s, f.priority, f.version),
        (true, &b"top"[..], 10, 100, 0)
    );
    assert_eq!((f.tags, f.access), (None, Access(0)));
    let Command::Function(f) = plugin("FUNCTION f 30 h t members -1 7\n") else {
        panic!()
    };
    assert_eq!(
        (f.global, f.timeout_s, f.access, f.priority, f.version),
        (false, 30, Access::MEMBER, 100, 7)
    );
    assert_eq!(Access::from_hex_or_role(b"0xffff"), Access::ALL);
    assert!(rejected("FUNCTION f 30\n"));
}

#[test]
fn a_function_is_removed_by_its_name() {
    assert_eq!(
        plugin("FUNCTION_DEL GLOBAL f\n"),
        Command::FunctionDel {
            global: true,
            name: b"f"
        }
    );
    assert!(rejected("FUNCTION_DEL GLOBAL\n"));
}

#[test]
fn progress_needs_no_total() {
    let Command::Progress(p) = plugin("FUNCTION_PROGRESS tx 1\n") else {
        panic!()
    };
    assert_eq!((p.transaction, p.done, p.all), (Some(&b"tx"[..]), 1, 0));
}

#[test]
fn the_body_of_a_result_is_not_read_for_keywords() {
    let mut parser = Parser::new(Repertoire::Plugins);
    let begin = parser
        .parse(b"FUNCTION_RESULT_BEGIN tx 302 json 100\n")
        .unwrap();
    let expected = ResultBegin {
        transaction: Some(b"tx"),
        status: BACKEND_RESPONSE_INVALID,
        format: Some(ResultFormat::Json),
        expires: 100,
    };
    assert_eq!(begin, Some(Event::Command(Command::ResultBegin(expected))));
    // body lines are not parsed, not even keywords or look-alikes of the end
    for line in [
        "EXIT\n",
        "'FUNCTION_RESULT_END'\n",
        "FUNCTION_RESULT_ENDS\n",
        "\n",
    ] {
        assert_eq!(parser.parse(line.as_bytes()).unwrap(), None);
    }
    let Some(Event::Body(body)) = parser.parse(b"  FUNCTION_RESULT_END whatever\n").unwrap() else {
        panic!()
    };
    assert_eq!(
        body.kind,
        BodyKind::FunctionResult {
            transaction: Some(b"tx".to_vec())
        }
    );
    assert_eq!(
        body.data,
        b"EXIT\n'FUNCTION_RESULT_END'\nFUNCTION_RESULT_ENDS\n\n"
    );
    assert_eq!(parser.deferred(), None);
}

#[test]
fn an_incomplete_begin_of_a_result_still_opens_a_body() {
    let mut parser = Parser::new(Repertoire::Plugins);
    parser.parse(b"FUNCTION_RESULT_BEGIN\n").unwrap();
    parser.discard_body();
    assert_eq!(parser.parse(b"data\n").unwrap(), None);
    let Some(Event::Body(body)) = parser.parse(b"FUNCTION_RESULT_END\n").unwrap() else {
        panic!()
    };
    assert_eq!(
        (body.data.len(), body.kind),
        (0, BodyKind::FunctionResult { transaction: None })
    );
}

#[test]
fn a_body_beyond_the_limit_is_an_error() {
    let mut parser = Parser::new(Repertoire::Streaming);
    parser.parse(b"JSON ML_MODEL\n").unwrap();
    let chunk = vec![b'x'; nd_plugin_proto::DEFERRED_MAX];
    assert_eq!(parser.parse(&chunk).unwrap(), None);
    assert_eq!(
        parser.parse(b"y"),
        Err(Error::BodyTooLarge {
            end_keyword: "JSON_PAYLOAD_END"
        })
    );
}

#[test]
fn the_end_of_a_definition_may_leave_out_the_clock() {
    let Command::ChartDefinitionEnd(e) = child("CHART_DEFINITION_END 5 9\n") else {
        panic!()
    };
    assert_eq!(
        (e.first_entry, e.last_entry, e.wall_clock_time),
        (5, 9, None)
    );
}

#[test]
fn a_replicated_window_is_checked_against_the_clock() {
    let Command::ReplayBegin(b) = child("RBEGIN '' 100 101 200\n") else {
        panic!()
    };
    let window = ReplayWindow {
        start_time: 100,
        end_time: 101,
        wall_clock_time: 200,
    };
    assert_eq!((b.id, b.accept(1, 0)), (None, Some(window)));
    // the tolerance is wider when the child sends no clock
    let Command::ReplayBegin(b) = child("RBEGIN c 100 105\n") else {
        panic!()
    };
    assert_eq!(b.accept(1, 99), None);
    assert!(b.accept(1, 100).is_some());
    let Command::ReplayBegin(b) = child("RBEGIN c\n") else {
        panic!()
    };
    assert_eq!((b.window, b.accept(1, 100)), (None, None));
}

#[test]
fn a_replicated_point_that_is_no_number_or_marked_empty_is_a_gap() {
    let Command::ReplaySet(s) = child("RSET d '' A\n") else {
        panic!()
    };
    assert_eq!(s.sample(), (0.0, SnFlags::NOT_ANOMALOUS));
    let Command::ReplaySet(s) = child("RSET\n") else {
        panic!()
    };
    assert_eq!((s.dimension, s.sample().1), (None, SnFlags::NONE));
    for line in ["RSET d 1 AE\n", "RSET d null\n", "RSET d nan A\n"] {
        let Command::ReplaySet(s) = child(line) else {
            panic!()
        };
        let (value, flags) = s.sample();
        assert!(value.is_nan() && flags == EMPTY_SLOT, "{line}");
    }
}

#[test]
fn the_states_of_a_replicated_collection_are_read() {
    let Command::ReplayDimensionState(s) = child("RDSTATE d #B 5 @D/wAAAAAAAA\n") else {
        panic!()
    };
    assert_eq!(
        (s.last_collected_ut, s.last_collected_value.as_i64()),
        (1, 5)
    );
    assert_eq!((s.last_calculated_value, s.last_stored_value), (1.0, 0.0));
    let state = ReplayChartState {
        last_collected_ut: 3,
        last_updated_ut: 0,
    };
    assert_eq!(child("RSSTATE 3\n"), Command::ReplayChartState(state));
}

#[test]
fn replication_ends_with_streaming_only_if_it_says_true() {
    let Command::ReplayEnd(r) = child("REND 1 2 3 true 4 5\n") else {
        panic!()
    };
    assert_eq!(
        (
            r.update_every,
            r.last_requested,
            r.start_streaming,
            r.child_world_time
        ),
        (1, 5, true, None)
    );
    let Command::ReplayEnd(r) = child("REND #B 2 3 x 4 5\n") else {
        panic!()
    };
    assert_eq!((r.update_every, r.start_streaming), (1, false));
    assert!(rejected("REND 1 2 3 true 4\n"));
}

const GUID: &str = "0123456789ABCDEF0123456789abcdef";

#[test]
fn a_host_is_defined_with_its_guid_and_labels() {
    let line = format!("HOST_DEFINE {GUID} node\n");
    let Command::HostDefine {
        guid: parsed,
        hostname,
    } = plugin(&line)
    else {
        panic!()
    };
    assert_eq!(
        (parsed.to_string().as_str(), hostname),
        ("01234567-89ab-cdef-0123-456789abcdef", &b"node"[..])
    );
    let Command::HostLabelDefine(l) = plugin("HOST_LABEL _node_stale_after_seconds 30\n") else {
        panic!()
    };
    assert_eq!(l.node_stale_after_seconds, Some(30));
    for line in [
        "HOST_DEFINE nope node\n",
        "HOST_DEFINE x ''\n",
        "HOST_LABEL k\n",
    ] {
        assert!(rejected(line), "{line}");
    }
}

#[test]
fn a_host_is_chosen_by_its_guid_and_ours_by_none() {
    assert_eq!(plugin("HOST\n"), Command::Host(None));
    assert_eq!(plugin("HOST localhost\n"), Command::Host(None));
    assert!(matches!(
        plugin(&format!("HOST {GUID}\n")),
        Command::Host(Some(_))
    ));
    assert!(rejected("HOST nope\n"));
}

#[test]
fn a_host_that_is_not_claimed_says_null() {
    let line = format!("CLAIMED_ID {GUID} NULL\n");
    assert!(matches!(child(&line), Command::ClaimedId { claim_id, .. } if claim_id == [0; 16]));
    assert!(rejected(&format!("CLAIMED_ID {GUID} x\n")));
}

#[test]
fn every_word_of_a_new_config_is_read() {
    let line = "CONFIG a:b create running job /p dyncfg 'src' 'get | schema bogus' 0x8 ff restore-v1 g1 added\n";
    let Command::Config(c) = plugin(line) else {
        panic!()
    };
    let ConfigAction::Create(create) = c.action else {
        panic!()
    };
    assert_eq!(
        (c.id, create.status, create.config_type),
        (&b"a:b"[..], Status::Running, ConfigType::Job)
    );
    assert_eq!(
        (create.path, create.source_type, create.source),
        (Some(&b"/p"[..]), SourceType::Dyncfg, Some(&b"src"[..]))
    );
    assert_eq!(create.cmds.names().collect::<Vec<_>>(), ["get", "schema"]);
    assert!(create.cmds.contains(Cmds::GET));
    assert_eq!(
        (create.view_access, create.edit_access),
        (Access(8), Access(0xff))
    );
    assert_eq!(
        create.restore,
        Some(Restore {
            generation: b"g1",
            role: Some(b"added")
        })
    );
}

#[test]
fn the_restore_words_of_a_config_are_read_or_refused() {
    let action = |line: &str| match plugin(line) {
        Command::Config(c) => format!("{:?}", c.action),
        other => panic!("{other:?}"),
    };
    assert!(action("CONFIG i delete extra words\n").contains("generation: None, unlist: false"));
    assert!(action("CONFIG i delete restore-v1 g unlist\n").contains("unlist: true"));
    assert!(action("CONFIG i delete x y unlist\n").contains("unlist: false"));
    assert!(action("CONFIG i status failed restore-v1 g\n").contains("Failed"));
    assert!(action("CONFIG i restore-v1 g 7\n").contains("revision: 7"));
    assert!(action("CONFIG i CREATE\n").contains("Unknown"));
    for line in [
        "CONFIG i\n",
        "CONFIG i restore-v1 g 0\n",
        "CONFIG i restore-v1 g 1x\n",
        "CONFIG i delete restore-v1\n",
        "CONFIG i delete restore-v1 g other\n",
        "CONFIG i status failed restore-v1 'a b'\n",
    ] {
        assert!(rejected(line), "{line}");
    }
}

#[test]
fn each_peer_has_its_own_keywords() {
    for line in [
        "BEGIN2 a 1 1 1\n",
        "SET2 a 1 1 A\n",
        "END2\n",
        "REND\n",
        "JSON x\n",
        "CLAIMED_ID a b\n",
    ] {
        assert_eq!(
            parse(Repertoire::Plugins, line),
            Err(Error::UnknownKeyword),
            "{line}"
        );
    }
    for line in [
        "HOST\n",
        "FLUSH\n",
        "EXIT\n",
        "DISABLE\n",
        "CONFIG a b\n",
        "TRUST_DURATIONS 1\n",
    ] {
        assert_eq!(
            parse(Repertoire::Streaming, line),
            Err(Error::UnknownKeyword),
            "{line}"
        );
    }
    assert_eq!(
        parse(Repertoire::Plugins, "begin x\n"),
        Err(Error::UnknownKeyword)
    );
    assert_eq!(child("DYNCFG_ENABLE x\n"), Command::Obsolete);
    assert_eq!(plugin("DELETE_JOB\n"), Command::Obsolete);
    assert_eq!(plugin("TRUST_DURATIONS 1\n"), Command::TrustDurations(true));
    assert!(rejected("TRUST_DURATIONS 2\n"));
    assert_eq!(
        Parser::new(Repertoire::Plugins).parse(b"  \n").unwrap(),
        None
    );
}

#[test]
fn lines_are_cut_at_newlines_across_chunks() {
    let mut lines = LineBuffer::new();
    let mut seen = Vec::new();
    for chunk in [&b"AB"[..], b"C\nDE\nF", b"", b"G", b"\n", b"H\n"] {
        let mut input = chunk;
        while let Some(line) = lines.next_line(&mut input).unwrap() {
            seen.push(line.to_vec());
        }
    }
    assert_eq!(seen, [&b"ABC\n"[..], b"DE\n", b"FG\n", b"H\n"]);
}

#[test]
fn garbage_never_panics() {
    let mut random = nd_test::Random::new(1);
    let tokens: &[&[u8]] = &[
        b"BEGIN2",
        b"SET2",
        b"BEGIN",
        b"SET",
        b"END",
        b"CHART",
        b"DIMENSION",
        b"CONFIG",
        b"LABEL",
        b"FUNCTION",
        b"FUNCTION_RESULT_BEGIN",
        b"FUNCTION_RESULT_END",
        b"RBEGIN",
        b"RSET",
        b"RDSTATE",
        b"REND",
        b"CLAIMED_ID",
        b"HOST",
        b"HOST_DEFINE",
        b"JSON",
        b"JSON_PAYLOAD_END",
        b"FUNCTION_PAYLOAD",
        b"FUNCTION_PAYLOAD_END",
        b"REPLAY_CHART",
        b"SLOT:",
        b"create",
        b"delete",
        b"restore-v1",
        b"unlist",
        b" ",
        b"=",
        b"'",
        b"\"",
        b"\\",
        b"\0",
        b"\xff",
        b"#",
        b"@",
        b"%",
        b"0x",
        b"-",
        b".",
        b"e",
        b"9999999999999999999999",
        b"e999999999",
    ];
    let mut parsers = [
        Parser::new(Repertoire::Plugins),
        Parser::new(Repertoire::Streaming),
    ];
    let mut parent = ParentParser::new();
    for _ in 0..200_000 {
        let mut line = Vec::new();
        for _ in 0..random.below(24) {
            line.extend_from_slice(random.one_of(tokens));
            if random.below(2) == 0 {
                line.push(b' ');
            }
        }
        line.push(b'\n');
        for parser in &mut parsers {
            if let Ok(Some(Event::Command(command))) = parser.parse(&line) {
                match command {
                    Command::Set2(s) => drop(s.sample(true)),
                    Command::ReplaySet(s) => drop(s.sample()),
                    Command::ReplayBegin(b) => drop(b.accept(i64::MAX, i64::MAX)),
                    _ => {}
                }
            }
        }
        parent.parse(&line).unwrap();
    }
}

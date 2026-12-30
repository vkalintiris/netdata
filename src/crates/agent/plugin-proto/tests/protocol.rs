// SPDX-License-Identifier: GPL-3.0-or-later
//! Keyword behaviour read from `pluginsd_parser.c`, `pluginsd_replication.c`, `pluginsd_functions.c`,
//! `pluginsd_dyncfg.c` and `stream-sender-execute.c`; written lines from the format strings of the senders.

use std::num::NonZeroU32;

use nd_base::{Algorithm, ChartType, SnFlags};
use nd_plugin_proto::command::*;
use nd_plugin_proto::dyncfg::{Cmds, ConfigType, SourceType, Status};
use nd_plugin_proto::parent::{Call, HistoryRequest, ParentCommand, ParentEvent, ReplayRequest};
use nd_plugin_proto::write::{
    self, Encodings, ReplayEndLine, ReplayFormat, ReplayWriter, SetValue, Value,
};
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

fn child(line: &str) -> Command<'_> {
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
fn chart_defaults() {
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

    for name in ["i", "t.i", "null", "(NULL)", "''", "t."] {
        let line = format!("CHART t.i {name}\n");
        let Command::Chart(c) = plugin(&line) else {
            panic!()
        };
        assert_eq!(c.name, None, "{name}");
    }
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
fn dimension_and_slots() {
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

    // a slot above the cap is consumed but unusable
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
    assert!(rejected("DIMENSION ''\n"));
}

#[test]
fn collection() {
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
fn interpolated() {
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
    assert_eq!(child("END2\n"), Command::End2);
    for line in ["BEGIN2 a 1 2\n", "SET2 d 1 1\n", "SET2 '' 1 1 A\n"] {
        assert!(rejected(line), "{line}");
    }
}

#[test]
fn metadata() {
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

    let Command::ChartLabel(l) = plugin("CLABEL k '' 2\n") else {
        panic!()
    };
    assert_eq!((l.name, l.value, l.source), (&b"k"[..], &b""[..], 2));
    let Command::HostLabel(l) = plugin("LABEL k 1 a  b c\n") else {
        panic!()
    };
    assert_eq!((l.source, l.value.as_ref()), (1, &b"a b c"[..]));
    assert!(rejected("CLABEL k v\n"));
    assert!(rejected("LABEL k 1\n"));

    let long = format!("LABEL k 1 {} {}\n", "x".repeat(20_000), "y");
    let Command::HostLabel(l) = plugin(&long) else {
        panic!()
    };
    assert_eq!(l.value.len(), nd_plugin_proto::LINE_MAX);
}

#[test]
fn functions() {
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
    assert_eq!(
        plugin("FUNCTION_DEL GLOBAL f\n"),
        Command::FunctionDel {
            global: true,
            name: b"f"
        }
    );
    assert!(rejected("FUNCTION_DEL GLOBAL\n"));
    let Command::Progress(p) = plugin("FUNCTION_PROGRESS tx 1\n") else {
        panic!()
    };
    assert_eq!((p.transaction, p.done, p.all), (Some(&b"tx"[..]), 1, 0));
}

#[test]
fn result_body() {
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

    // an incomplete begin line still opens a body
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
fn body_limit() {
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
fn replication() {
    let Command::ChartDefinitionEnd(e) = child("CHART_DEFINITION_END 5 9\n") else {
        panic!()
    };
    assert_eq!(
        (e.first_entry, e.last_entry, e.wall_clock_time),
        (5, 9, None)
    );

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

#[test]
fn hosts() {
    let guid = "0123456789ABCDEF0123456789abcdef";
    let line = format!("HOST_DEFINE {guid} node\n");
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
    assert_eq!(plugin("HOST\n"), Command::Host(None));
    assert_eq!(plugin("HOST localhost\n"), Command::Host(None));
    assert!(matches!(
        plugin(&format!("HOST {guid}\n")),
        Command::Host(Some(_))
    ));
    for line in [
        "HOST nope\n",
        "HOST_DEFINE nope node\n",
        "HOST_DEFINE x ''\n",
        "HOST_LABEL k\n",
    ] {
        assert!(rejected(line), "{line}");
    }

    let line = format!("CLAIMED_ID {guid} NULL\n");
    assert!(matches!(child(&line), Command::ClaimedId { claim_id, .. } if claim_id == [0; 16]));
    assert!(rejected(&format!("CLAIMED_ID {guid} x\n")));
}

#[test]
fn config() {
    let action = |line: &str| match parse(Repertoire::Plugins, line).unwrap() {
        Command::Config(c) => format!("{:?}", c.action),
        other => panic!("{other:?}"),
    };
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
fn repertoires() {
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
fn framing() {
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
fn parent_commands() {
    let mut parser = ParentParser::new();
    let call = Call {
        transaction: b"abc",
        timeout_s: 10,
        function: b"top a=b",
        access: Access(0x1b),
        source: Some(b"src"),
    };
    let mut line = Vec::new();
    write::call_function(
        &mut line,
        &write::FunctionCall {
            transaction: b"abc",
            timeout_s: 0,
            function: b"top a=b",
            access: call.access,
            source: b"src",
        },
        None,
    );
    assert_eq!(line, b"FUNCTION abc 0 \"top a=b\" \"0x1b\" \"src\"\n");
    assert_eq!(
        parser.parse(&line).unwrap(),
        Some(ParentEvent::Command(ParentCommand::Function(call)))
    );

    assert_eq!(
        parser
            .parse(b"FUNCTION_PAYLOAD abc 5 f any s application/json\n")
            .unwrap(),
        None
    );
    // only the exact line ends a payload
    for line in [&b"{\n"[..], b" FUNCTION_PAYLOAD_END\n", b"}\n"] {
        assert_eq!(parser.parse(line).unwrap(), None);
    }
    let Some(ParentEvent::Payload { header, payload }) =
        parser.parse(b"FUNCTION_PAYLOAD_END\n").unwrap()
    else {
        panic!()
    };
    assert_eq!(payload, b"{\n FUNCTION_PAYLOAD_END\n}\n");
    assert_eq!(header.call().map(|c| c.access), Some(Access::ANY));
    assert_eq!(header.content_type(), Some(&b"application/json"[..]));

    let range = |then_live| HistoryRequest::Range {
        after: 1,
        before: 2,
        then_live,
    };
    for (history, text) in [
        (range(true), "REPLAY_CHART \"a.b\" \"true\" 1 2\n"),
        (range(false), "REPLAY_CHART \"a.b\" \"false\" 1 2\n"),
        (
            HistoryRequest::GoLive,
            "REPLAY_CHART \"a.b\" \"true\" 0 0\n",
        ),
    ] {
        let mut line = Vec::new();
        write::replay_chart(&mut line, b"a.b", history);
        assert_eq!(line, text.as_bytes());
        let request = ReplayRequest {
            chart: b"a.b",
            history,
        };
        assert_eq!(
            parser.parse(&line).unwrap(),
            Some(ParentEvent::Command(ParentCommand::ReplayChart(request)))
        );
    }
    // without two times that are valid and not zero there is no range
    for line in [
        "REPLAY_CHART c false 0 0\n",
        "REPLAY_CHART c false 5 0\n",
        "REPLAY_CHART c false 0 5\n",
        "REPLAY_CHART c false 1 -2\n",
        "REPLAY_CHART c yes 10 2x\n",
        "REPLAY_CHART c yes 1 9223372036854775808\n",
    ] {
        let Some(ParentEvent::Command(ParentCommand::ReplayChart(r))) =
            parser.parse(line.as_bytes()).unwrap()
        else {
            panic!("{line}")
        };
        assert_eq!(r.history, HistoryRequest::GoLive, "{line}");
    }

    for line in [
        &b"QUIT\n"[..],
        b"FUNCTION a 1\n",
        b"FUNCTION_CANCEL\n",
        b"REPLAY_CHART c true 1\n",
        b"\n",
    ] {
        assert_eq!(parser.parse(line).unwrap(), Some(ParentEvent::Ignored));
    }
    assert_eq!(parser.parse(b"JSON STREAM_PATH\n").unwrap(), None);
    assert_eq!(parser.parse(b"{}\n").unwrap(), None);
    let json = ParentEvent::Json {
        kind: JsonKind::StreamPath,
        payload: b"{}\n".to_vec(),
    };
    assert_eq!(parser.parse(b"JSON_PAYLOAD_END\n").unwrap(), Some(json));
}

/// The lengths were tried on a C child: its parent may send a command line of 15487 bytes with the newline, and the
/// child disconnects at 15488. A payload line of 40000 bytes is accepted.
#[test]
fn parent_line_limit() {
    fn line(head: &str, len: usize) -> Vec<u8> {
        let mut line = head.as_bytes().to_vec();
        line.resize(len - 1, b'x');
        line.push(b'\n');
        line
    }

    for head in ["FUNCTION tx 10 ", "FUNCTION_PAYLOAD tx 10 "] {
        assert!(ParentParser::new().parse(&line(head, 15487)).is_ok());
        assert_eq!(
            ParentParser::new().parse(&line(head, 15488)),
            Err(Error::LineTooLong)
        );
    }

    // an unfinished line fails before its end arrives
    let mut parser = ParentParser::new();
    let mut lines = LineBuffer::new();
    let long = line("FUNCTION tx 10 ", 20000);
    let mut input = &long[..15487];
    assert_eq!(
        lines.next_line_within(&mut input, parser.line_limit()),
        Ok(None)
    );
    let mut input = &long[15487..15488];
    assert_eq!(
        lines.next_line_within(&mut input, parser.line_limit()),
        Err(Error::LineTooLong)
    );

    // lines of a payload are not bounded by it, and the limit comes back after the payload
    assert_eq!(parser.parse(b"FUNCTION_PAYLOAD tx 10 f\n"), Ok(None));
    let long = line("", 40000);
    let mut lines = LineBuffer::new();
    let mut input = long.as_slice();
    let next = lines.next_line_within(&mut input, parser.line_limit());
    assert_eq!(parser.parse(next.unwrap().unwrap()), Ok(None));
    assert!(parser.parse(b"FUNCTION_PAYLOAD_END\n").unwrap().is_some());
    assert_eq!(parser.line_limit(), 15487);
}

fn written(f: impl FnOnce(&mut Vec<u8>)) -> String {
    let mut out = Vec::new();
    f(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn definitions_written() {
    let hex = Encodings::metrics(false);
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
    let line = written(|o| write::chart(o, hex, Some(10), &chart));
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
    let line = written(|o| write::dimension(o, hex, None, &dimension));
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

    assert_eq!(
        written(|o| write::chart_label(o, b"k", b"v", 1)),
        "CLABEL \"k\" \"v\" 1\n"
    );
    assert_eq!(written(write::chart_label_commit), "CLABEL_COMMIT\n");
    assert_eq!(
        written(|o| write::chart_definition_end(o, 1, 2, 3)),
        "CHART_DEFINITION_END 1 2 3\n"
    );
    let host = written(|o| write::variable(o, write::VariableKind::Host, b"v", 2.5));
    assert_eq!(host, "VARIABLE HOST v = 2.5000000\n");
    assert_eq!(
        written(|o| write::host_label(o, b"k", 2, b"a b")),
        "LABEL \"k\" = 2 \"a b\"\n"
    );
    assert_eq!(written(write::overwrite_labels), "OVERWRITE labels\n");
}

#[test]
fn data_written() {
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
fn replication_written() {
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

/// The parent reads what the child writes, whatever they agreed on.
#[test]
fn replication_read_again() {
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
fn functions_written() {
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
    let result = written(|o| write::function_result(o, b"tx", 200, b"text/plain", 9, b"body"));
    assert_eq!(
        result,
        "FUNCTION_RESULT_BEGIN \"tx\" 200 \"text/plain\" 9\nbody\nFUNCTION_RESULT_END\n"
    );
    assert_eq!(
        written(|o| write::progress(o, b"tx", 1, 2)),
        "FUNCTION_PROGRESS 'tx' 1 2\n"
    );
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

#[test]
fn garbage_never_panics() {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut random = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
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
        for _ in 0..random(24) {
            line.extend_from_slice(tokens[random(tokens.len())]);
            if random(2) == 0 {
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

// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines of a parent, as its child reads them: `stream-sender-execute.c`.

use nd_plugin_proto::command::*;
use nd_plugin_proto::parent::{Call, HistoryRequest, ParentCommand, ParentEvent, ReplayRequest};
use nd_plugin_proto::write;
use nd_plugin_proto::{Error, LineBuffer, ParentParser};

#[test]
fn a_call_of_a_parent_is_read_as_it_was_written() {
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
}

#[test]
fn only_the_exact_line_ends_the_payload_of_a_call() {
    let mut parser = ParentParser::new();
    assert_eq!(
        parser
            .parse(b"FUNCTION_PAYLOAD abc 5 f any s application/json\n")
            .unwrap(),
        None
    );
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
}

#[test]
fn a_request_for_history_is_read_as_it_was_written() {
    let mut parser = ParentParser::new();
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
}

#[test]
fn a_request_without_two_valid_times_asks_for_no_history() {
    let mut parser = ParentParser::new();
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
}

#[test]
fn unknown_and_incomplete_lines_of_a_parent_are_ignored() {
    let mut parser = ParentParser::new();
    for line in [
        &b"QUIT\n"[..],
        b"FUNCTION a 1\n",
        b"FUNCTION_CANCEL\n",
        b"REPLAY_CHART c true 1\n",
        b"\n",
    ] {
        assert_eq!(parser.parse(line).unwrap(), Some(ParentEvent::Ignored));
    }
}

#[test]
fn the_json_of_a_parent_is_read_to_its_end() {
    let mut parser = ParentParser::new();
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
fn the_lines_of_a_parent_have_a_limit_but_not_those_of_a_payload() {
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

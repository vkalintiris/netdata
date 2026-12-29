// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected text: the writers of `stream-replication-sender.c` and `send_replay_chart_cmd()`.

use nd_text::split::Words;

use super::*;

#[test]
fn requests() {
    let request = Request {
        chart_id: "system.cpu".into(),
        start_streaming: true,
        after: 10,
        before: 20,
    };
    assert_eq!(
        request.render(),
        "REPLAY_CHART \"system.cpu\" \"true\" 10 20\n"
    );
    assert_eq!(
        Request::parse(&request.render()),
        Ok(ParsedRequest {
            request,
            bad_boolean: false
        })
    );

    let parsed = Request::parse("REPLAY_CHART c yes 10 2x").unwrap();
    assert!(parsed.bad_boolean && !parsed.request.start_streaming);
    assert_eq!((parsed.request.after, parsed.request.before), (0, 0));
    let big = Request::parse("REPLAY_CHART c true 1 9223372036854775808")
        .unwrap()
        .request;
    assert_eq!((big.after, big.before), (0, 0));
    assert_eq!(
        Request::parse("REPLAY_CHART c true 1"),
        Err(RequestError::Incomplete)
    );
    assert_eq!(Request::parse(""), Err(RequestError::OtherCommand));
}

fn respond(capabilities: Capabilities) -> String {
    let mut w = ResponseWriter::new(capabilities);
    w.begin_chart(5, "system.cpu");
    w.begin_point(5, 1000, 1001, 1002);
    w.set(1, "user", 1.5, SnFlags::NOT_ANOMALOUS.with(SnFlags::RESET));
    w.set(2, "system", f64::NAN, EMPTY_SLOT);
    w.set(3, "idle", -2.0, SnFlags::NONE);
    w.dimension_state(1, "user", 1000000, Collected::Integer(-3), 1.5, 2.0);
    w.chart_state(1000000, 2000000);
    w.end(&ResponseEnd {
        update_every: 1,
        db_first_entry: 2,
        db_last_entry: 3,
        start_streaming: true,
        after: 4,
        before: 5,
        wall_clock: 6,
    });
    w.into_text()
}

#[test]
fn decimal_response() {
    assert_eq!(
        respond(Capabilities::empty()),
        "RBEGIN 'system.cpu'\n\
         RBEGIN '' 1000 1001 1002\n\
         RSET \"user\" 1.5 R\n\
         RSET \"system\" null E\n\
         RSET \"idle\" -2 ''\n\
         RDSTATE 'user' 1000000 -3 1.5 2\n\
         RSSTATE 1000000 2000000\n\
         REND 1 2 3 true  4 5 6\n"
    );
}

#[test]
fn encoded_response() {
    let capabilities = Capabilities::SLOTS | Capabilities::IEEE754 | Capabilities::INTERPOLATED;
    let text = respond(capabilities);
    assert!(text.starts_with(
        "RBEGIN SLOT:#F 'system.cpu'\nRBEGIN SLOT:#F '' #Po #Pp #Pq\nRSET SLOT:#B \"user\" @"
    ));
    assert!(text.contains(" AR\n") && text.contains("RDSTATE SLOT:#B 'user' #D0JA -#D "));
    assert!(text.ends_with("REND #B #C #D true  #E #F #G\n"));

    let lines: Vec<_> = text
        .lines()
        .map(|line| {
            let words: Vec<&str> = Words::whitespace(line.as_bytes())
                .map(|w| std::str::from_utf8(w).unwrap())
                .collect();
            format!("{:?}", Line::parse(&words).unwrap())
        })
        .collect();
    assert_eq!(lines.len(), 8);

    assert_eq!(
        Line::parse(&["RBEGIN", "SLOT:#F", "", "#Po", "#Pp", "#Pq"]),
        Some(Line::Begin {
            slot: Some(5),
            chart_id: None,
            times: Some((1000, 1001)),
            wall_clock: Some(1002)
        })
    );
    assert_eq!(
        Line::parse(&["RSET", "user", "1.5", "AR"]),
        Some(Line::Set {
            slot: None,
            dimension_id: Some("user"),
            value: 1.5,
            flags: SnFlags::NOT_ANOMALOUS.with(SnFlags::RESET)
        })
    );
    // a missing value reads as 0: "NAN" in capitals is not the spelling of str2ndd()
    for words in [&["RSET", "d"][..], &["RSET", "d", ""]] {
        let expected = Line::Set {
            slot: None,
            dimension_id: Some("d"),
            value: 0.0,
            flags: SnFlags::NONE,
        };
        assert_eq!(Line::parse(words), Some(expected));
    }
    for words in [
        &["RSET", "d", "1", "AE"][..],
        &["RSET", "d", "null"],
        &["RSET", "d", "nan", "A"],
    ] {
        let Some(Line::Set { value, flags, .. }) = Line::parse(words) else {
            panic!("{words:?}")
        };
        assert!(value.is_nan() && flags == EMPTY_SLOT, "{words:?}");
    }
    assert_eq!(Line::parse(&["REND", "1", "2", "3", "true", "4"]), None);
    let Some(Line::End {
        end,
        bad_boolean,
        wall_clock,
    }) = Line::parse(&["REND", "#B", "2", "3", "x", "4", "5"])
    else {
        panic!()
    };
    assert_eq!(
        (end.update_every, end.before, bad_boolean, wall_clock),
        (1, 5, true, None)
    );
    assert_eq!(parse_collected("-#D", false), Collected::Integer(-3));
}

#[test]
fn unknown_chart_and_definition_end() {
    let mut w = ResponseWriter::new(Capabilities::SLOTS);
    w.unknown_chart("no.chart", 77);
    assert_eq!(
        w.text(),
        "RBEGIN SLOT:0 'no.chart'\nREND 0 0 0 true  0 0 77\n"
    );

    let end = ChartDefinitionEnd {
        first_entry: 1,
        last_entry: 2,
        wall_clock: 3,
    };
    assert_eq!(end.render(), "CHART_DEFINITION_END 1 2 3\n");
    assert_eq!(
        ChartDefinitionEnd::parse(&["CHART_DEFINITION_END", "1", "2", "3"], 9),
        end
    );
    assert_eq!(
        ChartDefinitionEnd::parse(&["CHART_DEFINITION_END"], 9).wall_clock,
        9
    );
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Data lines captured from a C child (built from the reference sources) streaming to a parent that asked for
//! replication: once with all of its capabilities, once without `IEEE754` and `SLOTS`. Parsing a line and writing
//! it back must give the same bytes.

use nd_plugin_proto::write::{
    self, Encodings, ReplayEndLine, ReplayFormat, ReplayWriter, SetValue, Value,
};
use nd_plugin_proto::{Command, Event, Parser, Repertoire};

const BINARY: &[&str] = &[
    "BEGIN2 SLOT:#B 'system.idlejitter' #B #BrM/Mb #\n",
    "SET2 SLOT:#B 'min' #BA @EBSQAAAAAAA A\n",
    "SET2 SLOT:#D 'average' #Bb # A\n",
    "END2\n",
    "RBEGIN SLOT:#N 'netdata.network_streaming'\n",
    "RBEGIN SLOT:#B '' #BrM/MS #BrM/MT #BrM/Mb\n",
    "RSET SLOT:#B \"min\" @EBSwAAAAAAA A\n",
    "RDSTATE SLOT:#C 'out' #GY8lwPr+k #Bm/ @A @A\n",
    "RSSTATE #GY8lwRl3g #GY8lwPrzA\n",
    "REND #B #BrM/Ma #BrM/Mb true  #A #A #BrM/Mb\n",
    "CHART_DEFINITION_END 1798566674 1798566681 1798566682\n",
];

const TEXT: &[&str] = &[
    "BEGIN2 'system.idlejitter' 0x1 0x6B33F344 #\n",
    "SET2 'min' 0x32 74 A\n",
    "SET2 'clients' 0x0 # A\n",
    "RBEGIN 'system.idlejitter'\n",
    "RBEGIN '' 1798566716 1798566717 1798566724\n",
    "RSET \"max\" 149 A\n",
    "RDSTATE 'out' 1798566724000584 4447 0 0\n",
    "RSSTATE 1798566724500000 1798566724000000\n",
    "REND 1 1798566716 1798566723 true  1798566716 1798566723 1798566724\n",
];

/// The line written again from what was parsed. The dimensions of the capture are integer ones.
fn rewrite(line: &str, ieee754: bool) -> Vec<u8> {
    let parsed = Parser::new(Repertoire::Streaming).parse(line.as_bytes());
    let Ok(Some(Event::Command(command))) = parsed else {
        panic!("{line:?}: {parsed:?}");
    };
    let e = Encodings::metrics(ieee754);
    let slot = |s: Option<std::num::NonZeroU32>| s.map(std::num::NonZeroU32::get);
    let mut out = Vec::new();
    match command {
        Command::Begin2(b) => write::begin2(
            &mut out,
            e,
            slot(b.slot),
            b.id,
            Value::Unsigned(b.update_every.as_u64()),
            Value::Unsigned(b.end_time.as_u64()),
            if b.wall_clock_time.raw() == b"#" {
                Value::Same
            } else {
                Value::Unsigned(b.wall_clock_time.as_u64())
            },
        ),
        Command::Set2(s) => write::set2(
            &mut out,
            e,
            slot(s.slot),
            s.dimension,
            Value::Signed(s.collected.as_i64()),
            s.value.map_or(Value::Same, |v| Value::Double(v.as_f64())),
            s.sample(false).flags,
        ),
        Command::End2 => write::end2(&mut out),
        Command::ChartDefinitionEnd(d) => write::chart_definition_end(
            &mut out,
            d.first_entry,
            d.last_entry,
            d.wall_clock_time.unwrap(),
        ),
        replay => return rewrite_replay(replay, ieee754),
    }
    out
}

/// The child without `IEEE754` had no `SLOTS` either.
fn rewrite_replay(command: Command<'_>, ieee754: bool) -> Vec<u8> {
    let mut out = ReplayWriter::new(ReplayFormat {
        slots: ieee754,
        ieee754,
        anomaly_bit: true,
    });
    let slot = |s: Option<std::num::NonZeroU32>| s.map_or(0, std::num::NonZeroU32::get);
    match command {
        Command::ReplayBegin(b) => match b.window {
            Some((start, end)) => out.begin_point(slot(b.slot), start, end, b.child_now.unwrap()),
            None => out.begin_chart(slot(b.slot), b.id.unwrap()),
        },
        Command::ReplaySet(s) => {
            out.set(
                slot(s.slot),
                s.dimension.unwrap(),
                s.value.as_f64(),
                s.flags,
            );
        }
        Command::ReplayDimensionState(s) => out.dimension_state(
            slot(s.slot),
            s.dimension.unwrap(),
            s.last_collected_ut,
            SetValue::Int(s.last_collected_value.as_i64()),
            s.last_calculated_value,
            s.last_stored_value,
        ),
        Command::ReplayChartState(s) => out.chart_state(s.last_collected_ut, s.last_updated_ut),
        Command::ReplayEnd(x) => out.end(&ReplayEndLine {
            update_every: x.update_every,
            first_entry: x.first_entry,
            last_entry: x.last_entry,
            start_streaming: x.start_streaming,
            after: x.first_requested,
            before: x.last_requested,
            now: x.child_world_time.unwrap(),
        }),
        other => panic!("{other:?}"),
    }
    out.into_text()
}

#[test]
fn lines_of_a_c_child_are_written_back_byte_by_byte() {
    for (lines, ieee754) in [(BINARY, true), (TEXT, false)] {
        for line in lines {
            assert_eq!(String::from_utf8_lossy(&rewrite(line, ieee754)), *line);
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Throughput of receiving interpolated data: framing, parsing and decoding of `BEGIN2`, `SET2` and `END2`.
//!
//! `cargo run --release -p nd-plugin-proto --example hot_path`

use std::hint::black_box;
use std::time::Instant;

use nd_plugin_proto::{Command, Event, LineBuffer, Parser, Repertoire};

/// One chart of ten dimensions, as a child with all capabilities sends it.
fn chart_update(out: &mut Vec<u8>) {
    out.extend_from_slice(b"BEGIN2 SLOT:#B 'netdata.db_samples_collected' #B #BrM/Mb #\n");
    for _ in 0..10 {
        out.extend_from_slice(b"SET2 SLOT:#C 'tier0' #IN @EBQf+LUWpm2 A\n");
    }
    out.extend_from_slice(b"END2\n");
}

fn main() {
    const CHARTS: usize = 10_000;
    const ROUNDS: usize = 100;
    let mut stream = Vec::new();
    for _ in 0..CHARTS {
        chart_update(&mut stream);
    }

    let mut lines = LineBuffer::new();
    let mut parser = Parser::new(Repertoire::Streaming);
    let (mut count, mut sum) = (0u64, 0.0);
    let started = Instant::now();
    for _ in 0..ROUNDS {
        // reads of the size C uses, so that some lines are split
        for mut input in black_box(&stream).chunks(16 * 1024) {
            while let Some(line) = lines.next_line(&mut input).expect("line") {
                count += 1;
                match parser.parse(line).expect("command") {
                    Some(Event::Command(Command::Set2(set))) => sum += set.sample(false).value,
                    Some(Event::Command(Command::Begin2(begin))) => {
                        let end_time = begin.end_time.as_time();
                        black_box((begin.update_every.as_time(), begin.wall_clock(end_time)));
                    }
                    other => {
                        black_box(&other);
                    }
                }
            }
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    black_box(sum);
    println!(
        "{count} lines in {seconds:.2} s: {:.1} M lines/s, {:.0} ns per line, {:.0} MB/s",
        count as f64 / seconds / 1e6,
        seconds / count as f64 * 1e9,
        (stream.len() * ROUNDS) as f64 / seconds / 1e6,
    );
}

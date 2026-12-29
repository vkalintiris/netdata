// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs a script from the standard input, one step per line, and writes an answer for each. The steps are in `replay.rs`.
use netdata_alert_rules::replay::Replay;
use std::io::{BufRead, BufWriter, Write, stdin, stdout};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut out = BufWriter::new(stdout().lock());
    let mut replay = Replay::default();
    for line in stdin().lock().lines() {
        let answer = replay.step(serde_json::from_str(&line?)?);
        writeln!(out, "{answer}")?;
    }
    Ok(())
}

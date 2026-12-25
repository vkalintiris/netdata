// SPDX-License-Identifier: GPL-3.0-or-later
//! `health-check TRACE...`: compares the Rust engine with the traces of the C engine and prints each difference.

use std::process::ExitCode;

use netdata_health_engine::check::check;

fn main() -> ExitCode {
    let mut same = true;
    for path in std::env::args().skip(1) {
        let report = match check(path.as_ref()) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("{path}: {error}");
                return ExitCode::from(2);
            }
        };
        println!("{path}: {} compared", report.compared);
        for difference in &report.differences {
            println!("{path}: {difference}");
        }
        same &= report.differences.is_empty() && report.compared > 0;
    }
    if same {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

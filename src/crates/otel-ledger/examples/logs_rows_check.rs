//! Check the `rows` operation offline over copies of a plugin's WAL and
//! index directories (read only, as `logs_judge` reads them). A development
//! tool.
//!
//! ```text
//! logs_rows_check --wal-dir <dir> --sfst-dir <dir> compare --case '<json>'...
//! logs_rows_check --wal-dir <dir> --sfst-dir <dir> time --request '<json>' [--pages N] [--repeat N]
//! ```
//!
//! `compare` walks each case (`otel_ledger::offline::rows_check::Case` as
//! JSON) with the existing request and with `rows`, page by page, and prints
//! one line per case: `PASS` or `FAIL`, the records and pages of each, and the
//! first difference. `time` answers a `rows` request, follows its
//! continuation for `--pages` pages, and prints the wall time of each page.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    wal_dir: std::path::PathBuf,
    #[arg(long)]
    sfst_dir: std::path::PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Compare {
        #[arg(long = "case", required = true)]
        cases: Vec<String>,
    },
    Time {
        #[arg(long)]
        request: String,
        #[arg(long, default_value_t = 1)]
        pages: usize,
        #[arg(long, default_value_t = 1)]
        repeat: usize,
    },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::WARN)
        .init();
    match run(Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> anyhow::Result<bool> {
    let (judge, _) = otel_ledger::offline::LogsJudge::open(&args.wal_dir, &args.sfst_dir, None)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match args.command {
        Command::Compare { cases } => {
            let mut all = true;
            for text in cases {
                let case: otel_ledger::offline::rows_check::Case = serde_json::from_str(&text)?;
                let outcome = runtime.block_on(judge.check_rows(&case))?;
                let pass = outcome.difference.is_none() && outcome.old_rows > 0;
                all &= pass;
                println!(
                    "{} {text} old_rows={} new_rows={} old_pages={} new_pages={} compared={} long_values={} difference={:?}",
                    if pass { "PASS" } else { "FAIL" },
                    outcome.old_rows,
                    outcome.new_rows,
                    outcome.old_pages,
                    outcome.new_pages,
                    outcome.compared,
                    outcome.long_values,
                    outcome.difference,
                );
            }
            Ok(all)
        }
        Command::Time {
            request,
            pages,
            repeat,
        } => {
            let body: Value = serde_json::from_str(&request)?;
            for _ in 0..repeat {
                let mut call = body.clone();
                for page in 0..pages {
                    let start = std::time::Instant::now();
                    let v = runtime.block_on(judge.answer_op(call.clone()))?;
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    let status = &v["status"];
                    let rows = v["rows"].as_array().map_or(0, Vec::len);
                    println!(
                        "page={page} wall_ms={ms:.1} rows={rows} bytes={} covered={} complete={} issues={}",
                        serde_json::to_vec(&v)?.len(),
                        status["covered"],
                        status["complete"],
                        status["issues"],
                    );
                    if status["complete"] == true {
                        break;
                    }
                    if let Some(last) = v["rows"].as_array().and_then(|r| r.last()) {
                        call["anchor"] = json!({"id": last["id"]});
                    }
                    call["next"] = status["next"].clone();
                }
            }
            Ok(true)
        }
    }
}

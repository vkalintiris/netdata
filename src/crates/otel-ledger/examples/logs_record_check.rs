//! Check `record` and time `record` and `suggest` offline over copies of a
//! plugin's WAL and index directories (read only, as `logs_judge` reads
//! them). A development tool.
//!
//! ```text
//! logs_record_check --wal-dir <dir> --sfst-dir <dir> compare --case '<json>'...
//! logs_record_check --wal-dir <dir> --sfst-dir <dir> ids --request '<rows json>' [--calls N]
//! logs_record_check --wal-dir <dir> --sfst-dir <dir> time --request '<json>' [--calls N] [--repeat N] [--show]
//! ```
//!
//! `compare` walks each case (`otel_ledger::offline::record_check::Case` as
//! JSON) with `rows` and reads its rows again with `record`, printing one
//! `PASS` or `FAIL` line per case. `ids` prints the id and time of every row
//! of a `rows` request, following its continuation for up to `--calls`
//! calls. `time` answers a request of the operations, follows
//! its continuation for up to `--calls` calls, and prints the wall time of
//! each call; `--repeat` asks the whole question again in the same process.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::Value;

/// A question continued longer than this is a bug of the walk.
const MAX_CALLS: usize = 100_000;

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
    Ids {
        #[arg(long)]
        request: String,
        #[arg(long, default_value_t = 1)]
        calls: usize,
    },
    Time {
        #[arg(long)]
        request: String,
        #[arg(long, default_value_t = 1)]
        calls: usize,
        #[arg(long, default_value_t = 1)]
        repeat: usize,
        /// Print each answer whole after its line.
        #[arg(long)]
        show: bool,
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
                let case: otel_ledger::offline::record_check::Case = serde_json::from_str(&text)?;
                let outcome = runtime.block_on(judge.check_records(&case))?;
                let pass = outcome.difference.is_none() && outcome.records > 0;
                all &= pass;
                println!(
                    "{} {text} rows={} records={} long_values={} difference={:?}",
                    if pass { "PASS" } else { "FAIL" },
                    outcome.rows,
                    outcome.records,
                    outcome.long_values,
                    outcome.difference,
                );
            }
            Ok(all)
        }
        Command::Ids { request, calls } => {
            let mut call: Value = serde_json::from_str(&request)?;
            for _ in 0..calls.min(MAX_CALLS) {
                let v = runtime.block_on(judge.answer_op(call.clone()))?;
                for row in v["rows"].as_array().into_iter().flatten() {
                    println!(
                        "{} {}",
                        row["id"].as_str().unwrap_or(""),
                        row["t"].as_str().unwrap_or("")
                    );
                }
                let Some(next) = v["status"].get("next") else {
                    break;
                };
                call["next"] = next.clone();
            }
            Ok(true)
        }
        Command::Time {
            request,
            calls,
            repeat,
            show,
        } => {
            let body: Value = serde_json::from_str(&request)?;
            for round in 0..repeat {
                let mut call = body.clone();
                let mut total = 0.0;
                for n in 0..calls.min(MAX_CALLS) {
                    let start = std::time::Instant::now();
                    let v = runtime.block_on(judge.answer_op(call.clone()))?;
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    total += ms;
                    if show {
                        println!("{v}");
                    }
                    let status = &v["status"];
                    println!(
                        "round={round} call={n} wall_ms={ms:.1} bytes={} values={} record={} gone={} covered={} complete={} issues={}",
                        serde_json::to_vec(&v)?.len(),
                        v["values"].as_array().map_or(0, Vec::len),
                        v.get("record").is_some(),
                        v.get("gone").is_some(),
                        status["covered"],
                        status["complete"],
                        v.get("issues").unwrap_or(&status["issues"]),
                    );
                    let Some(next) = status.get("next") else {
                        break;
                    };
                    call["next"] = next.clone();
                }
                println!("round={round} total_ms={total:.1}");
            }
            Ok(true)
        }
    }
}

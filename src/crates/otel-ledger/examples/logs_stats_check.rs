//! Check the `stats` operation offline over copies of a plugin's WAL and
//! index directories (read only, as `logs_judge` reads them). A development
//! tool.
//!
//! ```text
//! logs_stats_check --wal-dir <dir> --sfst-dir <dir> compare --case '<json>'...
//! logs_stats_check --wal-dir <dir> --sfst-dir <dir> time --request '<json>' [--old '<json>'] [--repeat N]
//! ```
//!
//! `compare` walks each case (`otel_ledger::offline::stats_check::Case` as
//! JSON) with the existing request and with `stats`, and prints one line per
//! case: `PASS` or `FAIL`, the totals, the calls, what was compared and the
//! first difference. `time` answers a `stats` request and follows its
//! continuation to the end of the window, printing each call's wall time and
//! the whole; with `--old` it also times that existing request.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::Value;

/// A walk longer than this is a bug of the walk.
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
    Time {
        #[arg(long)]
        request: String,
        #[arg(long)]
        old: Option<String>,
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
                let case: otel_ledger::offline::stats_check::Case = serde_json::from_str(&text)?;
                let outcome = runtime.block_on(judge.check_stats(&case))?;
                let pass = outcome.difference.is_none() && outcome.old_total > 0;
                all &= pass;
                println!(
                    "{} {text} old_total={} new_total={} calls={} buckets={} values={} partial_buckets={} skipped={:?} difference={:?}",
                    if pass { "PASS" } else { "FAIL" },
                    outcome.old_total,
                    outcome.new_total,
                    outcome.calls,
                    outcome.buckets,
                    outcome.values,
                    outcome.partial_buckets,
                    outcome.skipped,
                    outcome.difference,
                );
            }
            Ok(all)
        }
        Command::Time {
            request,
            old,
            repeat,
        } => {
            let body: Value = serde_json::from_str(&request)?;
            let old: Option<Value> = old.map(|o| serde_json::from_str(&o)).transpose()?;
            for round in 0..repeat {
                let whole = std::time::Instant::now();
                let mut next: Option<Value> = None;
                let mut calls = 0;
                let mut total = 0u64;
                loop {
                    let mut call = body.clone();
                    if let Some(next) = &next {
                        call["next"] = next.clone();
                    }
                    let start = std::time::Instant::now();
                    let v = runtime.block_on(judge.answer_op(call))?;
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    calls += 1;
                    let status = &v["status"];
                    let mut count = 0u64;
                    for bucket in v["timeline"]["buckets"].as_array().into_iter().flatten() {
                        count += bucket["count"].as_u64().unwrap_or_default();
                    }
                    total += count;
                    println!(
                        "round={round} call={calls} wall_ms={ms:.1} count={count} bytes={} covered={} next_files={} remaining={} issues={}",
                        serde_json::to_vec(&v)?.len(),
                        status["covered"],
                        status["next"]["files"],
                        status["remaining"],
                        status["issues"],
                    );
                    if status["complete"] == true {
                        break;
                    }
                    next = Some(status["next"].clone());
                    anyhow::ensure!(calls < MAX_CALLS, "the stats walk did not end");
                }
                println!(
                    "round={round} whole_ms={:.1} calls={calls} total={total}",
                    whole.elapsed().as_secs_f64() * 1000.0
                );
                if let Some(old) = &old {
                    let start = std::time::Instant::now();
                    let answer = runtime.block_on(judge.answer(&serde_json::to_vec(old)?))?;
                    let v: Value = serde_json::from_slice(&answer.bytes)?;
                    println!(
                        "round={round} old_ms={:.1} old_matched={} old_sources={}",
                        start.elapsed().as_secs_f64() * 1000.0,
                        v["items"]["matched"],
                        answer.sources,
                    );
                }
            }
            Ok(true)
        }
    }
}
